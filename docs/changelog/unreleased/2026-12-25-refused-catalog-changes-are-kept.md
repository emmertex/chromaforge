## Fixes

- **A recent change that can't be applied when a library opens is no longer dropped:** a notice says so, and the change is kept in a file in the library folder.
  - **A catalog change that can't be replayed is kept:** if a change in the catalog's list of recent changes can be read but no longer applies, the list is copied to `catalog.log.damaged-<number>` and a notice says how many changes are not in the library. Before, they were dropped at the next save without a word.
