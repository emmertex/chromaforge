### Backups hold the lists of photos the face and focus scans have been through
- A backup, and the copy kept before an upgrade, now hold `face-scanned.bin` and `focus-scanned.bin`: which photos the face scan and the focus scan have already looked at. A scan of a large library takes days, so a library restored from a backup no longer starts over from the first photo. Thumbnails and Smart Previews are not kept.
- A scan that has finished photos since the last backup now counts as a change, so a library that was only scanned is backed up at quit.
- Before a backup is copied, the lists a scan holds in memory are written, and a `presets.json` save that is still running is waited for; if it does not finish, the backup says so and can be tried again, instead of failing its check afterwards.
