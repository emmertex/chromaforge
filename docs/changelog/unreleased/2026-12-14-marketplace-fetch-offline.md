## Fixes

- **Plug-in updates without a connection:** a marketplace list fetch that never got through no longer counts as the day's fetch, the Plug-in Manager and the startup update check skip fetches while the internet is known to be unreachable (the app learns that from how its own requests end, and sends nothing to find out), the list fetch ends within a minute and can be cancelled, the automatic pass installs from the list only when it fetched it that time (its feed checks still run), and the Installed tab says when the marketplace's updates may be out of date.
