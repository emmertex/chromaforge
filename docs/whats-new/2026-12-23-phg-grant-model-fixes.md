### Plug-in permissions: stricter host and path checks
- A plug-in's request for a network or SFTP host must now be a plain host name or a canonical IPv4 address: names with an empty label (`a..b`), a leading or trailing hyphen, or spelled as a shortened or hexadecimal address (`127.1`, `0x7f000001`) are refused when the plug-in is installed, instead of being accepted and never matching.
- A path a plug-in names in a call may be at most 32 KiB, and a folder it asks for at most 4,096 bytes; a longer one is refused with the length instead of being walked.
- A folder allowed read-only that an update then asks to write to shows as not yet allowed in the Plug-in Manager until you allow the write.
- Revoking or denying a network or SFTP host also forgets the server certificates and host keys you had trusted for it; allowing the host again asks again.
- When a plug-in's timers or watches can't be saved to `plugins.json`, its log now says they stop when the app quits.
