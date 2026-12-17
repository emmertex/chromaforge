### Limits that say so
- **A plug-in that isn't given everything** now says so: after exporting more than 10,000 files, or running a plug-in command with more than 10,000 photos selected, the app says how many were left out.
- **A plug-in field set on more than 10,000 photos**, in the Metadata panel or from a script, is refused with the limit in the message; only the first 10,000 were changed before. Scripts and agents that hand a plug-in a longer list of files, or ask for suggestions on more than 1,000 photos, are refused the same way.
- **A large import is finished whole after a restart**, however many photos it had; it stopped at about a million.
- **An export that can't be as large as you asked** (an enlargement past 512 megapixels, or a side past 65,535 pixels) carries a warning with the size written.
- **A photo over 100 megapixels** with a pixel-by-pixel plug-in filter now says, on export, that the filter ran on a smaller copy.
