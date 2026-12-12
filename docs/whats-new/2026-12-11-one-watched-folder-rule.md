### One "file has finished copying" rule for watched folders
- Tethered capture, Auto Import and plug-in watch folders each had their own copy of the rule for when a new file
  has finished arriving. They now share one (`crates/watch`): a file is taken once two looks in a row find it
  non-empty with the same size and modification time, and it hasn't been modified for the last 2 seconds (see
  "Watched folders wait until a file has been left alone"). Auto Import also forgets files that leave the watched
  folder, so its memory no longer grows over a long session.
