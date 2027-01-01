## Fixes

- **Image files:** writing a moved or cleared position no longer leaves the old altitude or place behind. (#2258)
  - A position moved by more than about a metre drops the altitude in the file's XMP. A cleared one also drops the destination and area name there.
