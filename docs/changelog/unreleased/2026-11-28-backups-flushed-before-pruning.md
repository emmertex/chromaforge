## Library

- **Scheduled backups flushed before pruning:** a scheduled backup was a plain copy, never flushed to disk, yet the oldest backups were pruned and the "backed up" mark saved right after it, so a power cut soon after quitting could leave a torn newest backup, which the restore hint then named. Each file is now copied, flushed and read back, and the folder flushed, before the mark is saved and older backups are pruned; a backup that fails is removed and the older ones are kept.
