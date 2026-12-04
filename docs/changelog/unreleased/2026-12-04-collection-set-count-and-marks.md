## Fixes

- **A collection set reports its photos:** the command line and MCP gave a set a count of 0 while its list and grid showed photos; it is now the number of photos in the collections inside it, each once, trashed photos left out. The sidebar still shows no number beside a set.
- **A smart collection that depends on a broken one is marked:** one that tests another smart collection whose rules need fixing, and one whose On This Day day can't be read, now show the ⚠ and tooltip of a collection with a broken rule in the Collections panel. Edit Smart Collection is unchanged.
