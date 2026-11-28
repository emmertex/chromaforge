## Import, export and formats

- **Names that differ only in case are one file:** an export's "never write over a file this export wrote" rule now compares names ignoring case and Unicode normalisation, as APFS, NTFS, exFAT and SMB do, so Overwrite no longer leaves one file for `Harbour.jpg` and `harbour.jpg` while reporting both written.
