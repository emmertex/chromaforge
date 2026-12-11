### One "file has finished copying" rule for watched folders
- Tethered capture, Auto Import and plug-in watch folders each had their own copy of the rule for when a new file
  has finished arriving. They now share one (`crates/watch`): a file is taken once two looks in a row find it
  non-empty and unchanged. Behaviour is the same. Auto Import now also forgets files that leave the watched folder,
  so its memory no longer grows over a long session.
