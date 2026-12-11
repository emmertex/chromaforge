## Library

- **Faster face scans of large libraries:** Face Maintenance reports how many photos it scanned and how many it skipped as already scanned, and can skip photos a quick look finds no face in (**Skip photos unlikely to have faces**; Rescan and Merge searches them in full). Scripts pass `skipUnlikely` to `faces.maintain`, which reports `skipped`, `scanned` and `unlikely` (issue #2030).
