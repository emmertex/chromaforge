### Scheduled backups are on disk before older ones go
- A scheduled backup's files are now flushed to disk and read back, and its folder flushed, before the oldest backups
  are removed and the backup is recorded as made. A backup that can't be written whole is removed and reported, and
  the older ones are kept, so a power cut just after quitting can no longer leave only a torn newest backup.
