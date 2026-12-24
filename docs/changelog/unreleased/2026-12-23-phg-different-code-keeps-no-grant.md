## Updater and security

- **Different plug-in code from a command keeps no permissions:** `plugin.install`, a command rollback and the control channel's Update All start different code with none of the old grants (folders, hosts, secrets, SFTP hosts, trusted certificates and host keys, lent upload servers, chosen folders and hosts), not only the programs; a signed file over an unsigned plug-in needs the user's yes to its signer. Installs, updates and rollbacks the user starts in the Plug-in Manager and the automatic update pass are unchanged.
