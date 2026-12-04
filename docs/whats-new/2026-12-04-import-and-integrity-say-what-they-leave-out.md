### Import and Test Integrity say what they leave out
- Import from Another Library's change preview now shows how many records of the other library couldn't be read, how many changes of its log couldn't be applied, and how many names in its collections are in neither library and were left out. A sound library shows none of these rows.
- Test Integrity says when opening found things a repair would change (a stack with fewer than two photos, a folder loop…). Nothing is changed for them; the command also returns the list as `inconsistencies`.
