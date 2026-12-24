## Fixes

- **A text box keeps the same last line at every resolution:** the allowance for a last line that reaches past the bottom of a text box was half a pixel at whatever resolution the text was laid out, so a line within that band was kept in the PDF and dropped in the preview or the other way round. The allowance is now half a point at every resolution, so the preview and the exports agree.
- **A text box too large to draw whole is refused:** the limit on one text box's ink rectangle is now its working memory (about 1 GiB, 20 bytes a pixel, so about 53 million pixels) instead of a side length, which allowed rectangles of 256 million pixels; a box between the two limits that used to be drawn is now refused with a message.
