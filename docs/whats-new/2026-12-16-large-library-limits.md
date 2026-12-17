### Large libraries keep their search index, face training and people list
- **The search index is no longer thrown away past 1 GB or a million photos** (about 520,000 photos with a 512-number model), which meant every photo was indexed again at each start. It may now take up to half of the computer's memory; when full, indexing stops and Settings says how many photos are not searchable, and an index too large to load is left as it is.
- **Trained faces and the people list** have a limit that follows the computer's memory instead of 32 MB, are never saved too large to be read back, and a trained-faces file that cannot be read is no longer replaced by the next training.
- **Export Collection Definition** refuses, instead of writing a file that the import would reject or bring back only in part.
- **Settings ▸ AI Models shows the search index's status again**, with its Pause, Clear and Restart buttons; they never appeared before.
- **A search that cannot run** is no longer shown as applied, an index too large to load says what to do, and the message at the top no longer starts with a command's name.
