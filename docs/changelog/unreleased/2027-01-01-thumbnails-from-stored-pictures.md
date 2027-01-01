## Performance

- **Thumbnails without re-reading raws:** changing the thumbnail size on a computer now makes them from pictures already stored, and a raw is read only once the size rests.
  - A thumbnail is scaled from the photo's stored 512 px thumbnail, another larger one or its large preview, when that picture shows the current settings.
  - A thumbnail file that was cut short is rendered again instead of showing grey.
