## Updater and security

- **A download cut short is never kept:** an HTTPS response whose body runs until the connection closes, and whose connection then ends without a TLS close_notify, is now an error instead of a complete body. This covers everything on the app's own network stack (Immich originals and requests, plug-in files, the offline place list, IPPS printing, the updater), as AI model downloads already were. A body with a length or chunked framing was already checked.
