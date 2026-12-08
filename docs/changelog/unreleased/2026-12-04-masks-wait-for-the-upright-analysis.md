## Fixes

- **A mask drawn under an automatic Upright that has not been analysed yet is no longer moved by the whole correction:** settings that name an automatic Upright mode (Auto, Level, Vertical, Full) without its stored analysis (an XMP, a command-line or hand-written edit) attached the photo's older masks through a frame without the correction, and the render then applied the whole correction to them. They stay where they were drawn until the analysis is stored, and the next edit attaches them.
