## Plug-ins

- **A script that installs different plug-in code gets none of the old permissions**; you allow them again in the Plug-in Manager. What you install, update or roll back there keeps them.
  - `plugin.install`, a command rollback and the control channel's Update All start different code with none of the old grants (folders, hosts, secrets, SFTP hosts, trusted certificates and host keys, lent upload servers, chosen folders and hosts), not only the programs; a signed file over an unsigned plug-in needs the user's yes to its signer. Installs, updates and rollbacks the user starts in the Plug-in Manager and the automatic update pass are unchanged.
  - A message button that a script puts on screen to go back to an earlier version keeps no permissions either.
- **Go Back on an automatic update's notice keeps what you allowed.**
  - A folder a plug-in can still read is shown with **Revoke**.
- **Revoking a plug-in's server also forgets the certificates and keys** you had trusted for it.
  - Host patterns in a manifest must be well-formed names or canonical IPv4 addresses; paths in plug-in calls are capped (32 KiB) and resolved in a few steps whatever their length; a read-only folder grant is not shown as allowed once an update asks to write; revoking a host forgets the certificates and host keys trusted for it.
