## Develop

- **Command line colour chart calibration checks its corners and lights**, and reads the patches where the app shows them.
  - The command line chart calibration reads the patches on the photo as the app shows it, so a lens correction the app leaves off no longer shifts them.
  - Corners that don't land on the chart are refused, as are two different lights that would be filed as the same one.
  - Shots with the same file name from different folders no longer overwrite each other's preview.
