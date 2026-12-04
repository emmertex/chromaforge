## Fixes

- **Legacy-library import:** one unreadable entry (a smart collection with a filter field this app lacks was enough) no longer makes the import keep only the photos and silently drop every collection, stack, keyword-list entry, folder record and saved location. Each list and each entry is read on its own; what can't be read is left out and counted in the library reader's report (the import window doesn't show the counts yet), together with the ops of a logged batch that didn't apply, the records after a damaged one and what had to be put right to hold together.
