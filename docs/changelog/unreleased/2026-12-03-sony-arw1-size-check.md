## Fixes

- **A damaged Sony A100/A200-era ARW can no longer claim a gigantic picture from a tiny file:** a version-1 ARW (the Sony DSLR-A100, A200 and their contemporaries) whose header named up to a billion samples over a few dozen bytes took two buffers of 2 GiB before it was found to be damaged; a strip too short to hold the samples it claims (three bits each at the least) is now refused first.
