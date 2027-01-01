## Fixes

- **Image files:** a check no longer hides a refused write, and once the file can take the change it waits to be written again. (#2258)
  - A write that fails for a reason that passes, such as a full disk, leaves the photo waiting.
