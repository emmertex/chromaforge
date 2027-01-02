## Fixes

- **Image files:** writing and reading people no longer drops face boxes or names that only the other side has. (#2258)
  - A file's face list with details the app does not keep, or an unnamed box the photo lacks there, is held unless you overwrite.
  - Reading a list that is only partly readable no longer removes a name.
