### Background work isn't redone for the same photos at every start
- Search indexing, the face scan, reading source colours and reading originals remember the photos they can't do: a picture that can't be read, or an original on a drive that isn't connected. They no longer try the same photos again at every start, and search indexing no longer pauses on them (issue #2236).
- A photo is tried again once its file changes (a new version picked up by Reload from Disk) or it is relinked to another file, and one whose original was away once the library opens with its drive connected again.
