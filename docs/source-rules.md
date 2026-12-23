# Source rules: commands on the sources shown

Some commands mean something different depending on the source shown in the Library: the Delete key takes photos
out of a collection but deletes them from a folder, and Remove from Collection needs a collection to remove from. This
page says what each of those commands does for each kind of source, and for several sources shown together (Cmd- or
Shift-click in the sidebar).

For several sources the most restrictive one wins: the first source, in the order they were chosen, that refuses a
command refuses it for all of them, with its own reason and its name. When every source allows the command, it runs on
each of them. A collection among a folder or a Catalog source (Picks, All Photographs…) therefore refuses Remove from
Collection: the folder holds no collection to take the photos out of.

The table comes from the engine (`crates/engine/src/source_rules.rs`, the `rule` function), which Remove from
Collection, Delete Photo and Remove from Catalog (the commands and their menu items) and the Delete key ask;
`library.sourceRules` returns it to agents. Delete Collection, Rename, Remove Folder and Add to Collection never act
on the sources shown: their rows say so. A test checks that the
table below matches it: when a rule changes, paste `source_rules::table_markdown()` between the markers.

<!-- source-rules:begin -->
### Remove from Collection

Several sources: runs on every collection shown, in one undo step, when each source allows it; otherwise refused with the reason of the first source that refuses.

| Source | What it does |
|---|---|
| Collection | acts on this source |
| Smart collection | refused: smart collections update automatically: change their rules |
| Collection set | refused: collection folders don't hold photos |
| Folder | refused: no album: pass `id` or show an album |
| Browsed folder (always shown alone) | refused: no album: pass `id` or show an album |
| All Photographs | refused: no album: pass `id` or show an album |
| Recently Added | refused: no album: pass `id` or show an album |
| Picks | refused: no album: pass `id` or show an album |
| Previous Import | refused: no album: pass `id` or show an album |
| Previous Export | refused: no album: pass `id` or show an album |
| Quick Collection | refused: no album: pass `id` or show an album |
| Recently Deleted (always shown alone) | refused: no album: pass `id` or show an album |
| Missing Photos (always shown alone) | refused: no album: pass `id` or show an album |
| On This Day (always shown alone) | refused: no album: pass `id` or show an album |

### Delete key

Several sources: deletes the photos when no collection, smart collection or collection set is shown; otherwise does what Remove from Collection does on them.

| Source | What it does |
|---|---|
| Collection | acts on this source |
| Smart collection | refused: smart collections update automatically: change their rules |
| Collection set | does nothing |
| Folder | deletes the photos (to Recently Deleted) |
| Browsed folder (always shown alone) | deletes the photos (to Recently Deleted) |
| All Photographs | deletes the photos (to Recently Deleted) |
| Recently Added | deletes the photos (to Recently Deleted) |
| Picks | deletes the photos (to Recently Deleted) |
| Previous Import | deletes the photos (to Recently Deleted) |
| Previous Export | deletes the photos (to Recently Deleted) |
| Quick Collection | deletes the photos (to Recently Deleted) |
| Recently Deleted (always shown alone) | deletes the photos (to Recently Deleted) |
| Missing Photos (always shown alone) | deletes the photos (to Recently Deleted) |
| On This Day (always shown alone) | deletes the photos (to Recently Deleted) |

### Delete Photo

Several sources: acts on the selected photos as for one source; the result lists the sources shown that held them.

| Source | What it does |
|---|---|
| Collection | acts on the selected photos |
| Smart collection | acts on the selected photos |
| Collection set | acts on the selected photos |
| Folder | acts on the selected photos |
| Browsed folder (always shown alone) | acts on the selected photos |
| All Photographs | acts on the selected photos |
| Recently Added | acts on the selected photos |
| Picks | acts on the selected photos |
| Previous Import | acts on the selected photos |
| Previous Export | acts on the selected photos |
| Quick Collection | acts on the selected photos |
| Recently Deleted (always shown alone) | acts on the selected photos |
| Missing Photos (always shown alone) | acts on the selected photos |
| On This Day (always shown alone) | acts on the selected photos |

### Remove from Catalog

Several sources: acts on the selected photos as for one source; the result lists the sources shown that held them.

| Source | What it does |
|---|---|
| Collection | acts on the selected photos |
| Smart collection | acts on the selected photos |
| Collection set | acts on the selected photos |
| Folder | acts on the selected photos |
| Browsed folder (always shown alone) | acts on the selected photos |
| All Photographs | acts on the selected photos |
| Recently Added | acts on the selected photos |
| Picks | acts on the selected photos |
| Previous Import | acts on the selected photos |
| Previous Export | acts on the selected photos |
| Quick Collection | acts on the selected photos |
| Recently Deleted (always shown alone) | acts on the selected photos |
| Missing Photos (always shown alone) | acts on the selected photos |
| On This Day (always shown alone) | acts on the selected photos |

### Delete Collection, Rename, Delete / Remove Folder

Several sources: acts on the row clicked only; Remove Folder's dialog and Delete Collection's hover say the other sources shown stay.

| Source | What it does |
|---|---|
| Collection | acts on the row clicked |
| Smart collection | acts on the row clicked |
| Collection set | acts on the row clicked |
| Folder | acts on the row clicked |
| Browsed folder (always shown alone) | acts on the row clicked |
| All Photographs | acts on the row clicked |
| Recently Added | acts on the row clicked |
| Picks | acts on the row clicked |
| Previous Import | acts on the row clicked |
| Previous Export | acts on the row clicked |
| Quick Collection | acts on the row clicked |
| Recently Deleted (always shown alone) | acts on the row clicked |
| Missing Photos (always shown alone) | acts on the row clicked |
| On This Day (always shown alone) | acts on the row clicked |

### Add to Collection

Several sources: never uses the sources shown.

| Source | What it does |
|---|---|
| Collection | acts on the named or target collection |
| Smart collection | acts on the named or target collection |
| Collection set | acts on the named or target collection |
| Folder | acts on the named or target collection |
| Browsed folder (always shown alone) | acts on the named or target collection |
| All Photographs | acts on the named or target collection |
| Recently Added | acts on the named or target collection |
| Picks | acts on the named or target collection |
| Previous Import | acts on the named or target collection |
| Previous Export | acts on the named or target collection |
| Quick Collection | acts on the named or target collection |
| Recently Deleted (always shown alone) | acts on the named or target collection |
| Missing Photos (always shown alone) | acts on the named or target collection |
| On This Day (always shown alone) | acts on the named or target collection |
<!-- source-rules:end -->
