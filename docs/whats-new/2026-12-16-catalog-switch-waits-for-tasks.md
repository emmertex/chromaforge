### Opening another catalog asks about running tasks
- Opening, creating, renaming or restoring a catalog while tasks run (an export, a plug-in at work) now asks first, as Quit does. Switch Anyway stops them and waits a few seconds behind a card before the other catalog opens; if one doesn't stop in time, the catalog open stays open and a notice says which task is still running.
- Plug-ins are told their catalog is closing (`job.stopReason` gives `switch`) and get the same short time to finish as at quit.
