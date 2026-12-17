### Quick Develop, Before/After and Remembered Objects fixes
- Quick Develop on several photos is one Undo step even in a long session, and with Auto Sync on it no longer spreads each photo's change to the others (nor edits selected photos you did not target).
- Quick Develop's preset choice reports the photos it really changed, and a call that names two choices at once is refused instead of applying the first.
- Swap Before and After Settings is one Undo step, and Set as Before from a Version picks the version you clicked even when two have the same name.
- Remembered Objects: a mistyped photo, mask or operation is refused instead of acting on the active one; a concepts file that cannot be read is reported instead of looking empty, and a newer file is left alone.
