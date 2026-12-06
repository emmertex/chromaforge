## Import, export and formats

- **Repeatable exports:** a photo's Subject, Background, sky, scene and depth selections are made from one picture of it, its preview-size decode, whichever render asks first. The same photo, settings and card now export to the same file in every run of the app (#1938). Before, the first render to ask decided them: the loupe's preview or the export's full-size picture, and one photo could export two ways (up to 80 levels apart on 2 % of its pixels). The loupe, previews and export still share one run of the models per photo.
