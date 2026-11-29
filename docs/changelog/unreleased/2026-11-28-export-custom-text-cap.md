## Import, export and formats

- **Long custom text in a file name:** a file-name template that repeated `{custom}` with a long Custom Text could build a name of many megabytes and stop the app. `{custom}` now counts toward the template's length cap like every other token, and uses at most the first 120 characters of the Custom Text.
