### Slideshow templates are not overwritten by a name that is taken
- Save Template refuses a name another user template has, instead of replacing that template's settings. Saving over the template that is applied updates it, and `slideshow.saveTemplate` takes `replace: true` to do the same.
- Applying a template finds it by its name in any case, and renaming one to a name made only of control characters or blanks is refused.
