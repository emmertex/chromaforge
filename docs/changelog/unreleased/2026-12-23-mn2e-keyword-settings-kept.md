## Fixes

- **A damaged AI keyword settings file is kept, not overwritten**, so your banned and extra words aren't lost.
  - An unreadable `ai-keywords.json` is reported (`fileNotUsed`) by `ml.keywords.settings` and by a `photo.aiKeywords` run, and saving settings moves it aside (`fileKeptAs`, `ai-keywords.unreadable.json`) instead of overwriting it with the defaults. Installing an AI search model now runs the context-length, vocabulary and required-file checks before anything is copied, as the model notes say.
