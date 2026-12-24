### Plug-in SFTP calls check more
- A plug-in using a saved upload server stays inside that server's folder in more cases: a path written with backslashes can't step out of it, the folder itself is never removed or renamed by the plug-in, and making folders never looks at or makes anything above it.
- A download that comes in a different size than the server said it has now fails and saves nothing, instead of leaving a short or endless file; an upload whose file changed while it was being sent says so.
- What a server writes is checked before a plug-in gets it: error texts are one bounded line, and a folder listing with names that are really paths (`a/b`, `..`) is refused.
- A saved upload server saved again while a plug-in call runs is never mixed up with the older one (its login with the old user or folder), and the saved password is hidden from the plug-in's log.
- A plug-in's folder watch refuses a folder whose name isn't valid text, instead of watching a different folder.
