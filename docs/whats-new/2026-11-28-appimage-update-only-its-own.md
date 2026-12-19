### AppImage updates replace only their own file
- A copy of the app installed another way (a package or a tarball) that was started from another AppImage's terminal
  or editor could take that AppImage for its own, replace it with an update and later delete its previous file. An
  update now replaces an AppImage only when this copy actually runs from it.
