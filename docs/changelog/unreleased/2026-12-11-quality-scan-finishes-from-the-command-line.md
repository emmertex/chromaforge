## Fixed

- `chromaforge-cli run photo.qualityScan` with `wait: true` no longer answers "done, 0 measured" for a folder of JPEGs and leaves the scan "in progress"; a scan still running when the CLI's commands end is finished and its scores written (the MCP server stops it and keeps what it measured). (#1768)
