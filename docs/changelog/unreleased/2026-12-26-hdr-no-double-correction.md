## Fixes

- **Windows: no double colour correction:** with a monitor in HDR or with automatic colour management, the app no longer applies a monitor profile on top of the conversion Windows makes.
  - This covers the screen's own profile and one chosen by hand, and a switch while the app runs is followed.
  - Settings > Display says so and offers no choice. A profile chosen earlier stays saved and is used again on a monitor in standard SDR.
  - `app.displayProfile` refuses a choice there and reports the same.
  - Windows' "Use legacy display ICC color management" compatibility option is no longer supported.
