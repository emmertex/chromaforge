## Fixes

- **Windows: no double colour correction in HDR or with automatic colour management.** The app stops applying monitor profiles when Windows manages the colours.
  - Settings > Display says so and offers no choice; a profile chosen earlier stays saved and is used again on a monitor in standard SDR. `app.displayProfile` refuses a choice there and reports the same. Windows' "Use legacy display ICC color management" compatibility option is no longer supported.
