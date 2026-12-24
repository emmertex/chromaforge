## Fixes

- **Plug-in SFTP calls check more:** a saved upload server's folder holds against backslash paths, a removal or rename of the folder itself, and `mkdir` with parents above it; a download of a different size than the server said is refused and leaves nothing; a server's error text and folder listing names are checked before a plug-in sees them; a saved server saved again mid-call is no longer paired with the old record; a folder watch refuses a folder whose name isn't valid text.
