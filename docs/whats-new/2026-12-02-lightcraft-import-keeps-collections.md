### LightCraft import keeps the collections it can read
- Importing a LightCraft library no longer drops every collection, stack, keyword-list entry, folder record and saved location when one of them can't be read (a smart collection with a rule this app doesn't have, say). Each is read on its own, and only the ones that can't be are left out.
- The import now counts what it left out or put right (collections, stacks, keywords, folder records, other entries, ops of a logged batch that didn't apply, records after a damaged one), so it can be told to you.
