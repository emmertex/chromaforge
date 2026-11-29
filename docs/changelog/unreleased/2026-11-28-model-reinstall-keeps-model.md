## Fixes

- **AI model reinstall:** `ml.models.download` and `ml.models.install` over an installed model deleted its folder (errors ignored) before renaming the verified copy in, so a failed rename left no model and a partly failed delete a broken one. Both now rename the installed folder aside, rename the new one in, then delete the old one, and put it back when the new one can't be moved in.
