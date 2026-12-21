## Fixes

- **A text box keeps the same last line at every resolution:** the allowance for a last line that reaches past the bottom of a text box was half a pixel at whatever resolution the text was laid out, so a line within that band was kept in the PDF and dropped in the preview or the other way round. The allowance is now half a point at every resolution, so the preview and the exports agree.
