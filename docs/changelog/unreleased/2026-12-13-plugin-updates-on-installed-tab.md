## Interface

- **One place for plug-in updates:** the Installed tab shows, checks and installs every update, from the plug-in's own feed when it has one, else from the marketplace; **Update automatically** is one setting per plug-in (the old global setting is not carried over, and every plug-in starts off); the Marketplace tab's update controls and **Refresh**, and the feed's **Check for updates** and **Check Now**, are gone. Commands: `plugin.setAutoUpdate` replaces `marketplace.setAutoUpdate`; `plugin.setUpdateCheck`, `plugin.checkUpdates` and `plugin.update` are retired.
