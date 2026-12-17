### Plug-in updates behave when you're offline
- When the marketplace list can't be fetched because there is no connection, that no longer counts as the day's fetch, so the next opportunity tries again. Once Chromaforge knows the internet is unreachable, opening the Plug-in Manager uses the saved list instead of waiting on a fetch, and the fetch's row in the activity list can be stopped.
- Automatic plug-in updates installed from the saved list while the list's host was down; they now install from the list only when they fetched it that time, and still check each plug-in's own feed.
- The Installed tab says when the marketplace's updates may be out of date, and why.
