### Immich sync: a damaged sync file is kept, not silently replaced
- If the sync file for an Immich account is damaged, the app keeps it beside the original (`.damaged`) and says so in the next sync's messages. A sync file that cannot be read at all is left alone and the sync stops until it can be.
- Linking a photo to an Immich asset that another photo was synced with no longer treats the new photo's blank fields as cleared, so they are not pushed to Immich.
- Applying a queued deletion first checks that the photo and the Immich asset are still linked to each other; an out-of-date entry is dropped.
- A failed change to the stacks in the catalog no longer leads the next sync to delete the stack on Immich.
