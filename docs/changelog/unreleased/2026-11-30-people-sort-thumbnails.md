## Library

- **People view, sorting:** a person's page sorts their faces by import order (as before), capture time oldest or newest first, folder, or largest face first; the choice persists (`person.sort`, `faces.person`'s `sort`).
- **Build Face Thumbnails:** Library ▸ Faces ▸ Build Face Thumbnails renders a tile of every face in the library into the thumbnail cache ahead of the People view (background, cancellable, `faces.buildThumbnails` with `status`/`cancel`), so scrolling People no longer renders tiles one by one.
