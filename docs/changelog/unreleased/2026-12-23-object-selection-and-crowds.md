## Fixes

- **People masks and Retouch keep every silhouette in a crowd photo** of 63 or more faces.
  - Photos with 63 or more faces no longer lose every per-person silhouette in People masks and Retouch; a Describe selection whose mask cannot be read back is reported as an error, not as "nothing found".
- **Object selection works on tall photos**, and a click outside the photo is refused with the reason.
- **Long AI prompts no longer slow the app down.**
  - Prompts for masks and object detection are read as the search box reads them, and a cut to the model's length is written to the log.
