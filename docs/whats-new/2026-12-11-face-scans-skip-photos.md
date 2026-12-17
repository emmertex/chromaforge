### Face scans say what they left out, and can leave out photos without faces
- Face Maintenance… tells you when a scan starts and when it finishes how many photos it scans and how many it skips because they were scanned already (issue #2030).
- Detect and Recognize and Scan New Items have a new **Skip photos unlikely to have faces** switch: each photo is looked at whole first, and where that finds no face the slower search for small faces is left out, so a large library finishes sooner. Rescan and Merge still searches every photo in full.
