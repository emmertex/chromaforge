## Fixes

- **The colour noise model is measured again when what it reads changes:** the model of how noisy the whole photo is was filed under a hand-kept list of settings that left out whether Source plug-in filters run (which stop the model being measured) and relied on the output size only loosely, so a model measured without the filters, or at another output size past 100 %, was reused. It is now filed under what the measurement reads, and a test moves every control and fails when a setting changes the model and not its filing.
