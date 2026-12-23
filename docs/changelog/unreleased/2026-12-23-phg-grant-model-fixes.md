## Updater and security

- **Plug-in permission checks tightened:** host patterns in a manifest must be well-formed names or canonical IPv4 addresses; paths in plug-in calls are capped (32 KiB) and resolved in a few steps whatever their length; a read-only folder grant is not shown as allowed once an update asks to write; revoking a host forgets the certificates and host keys trusted for it.
