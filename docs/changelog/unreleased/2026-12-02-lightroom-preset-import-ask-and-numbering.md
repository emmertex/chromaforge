## Fixes
- Importing a Lightroom Classic export preset set to **Ask what to do** for existing files now reports that it has no counterpart and that the preset adds a number to a name that exists.
- The guessed `naming_imageNumber…` and `naming_totalNumber…` file name tokens, which Lightroom does not write and which were read as the sequence number, are now reported as unknown tokens like any other.
