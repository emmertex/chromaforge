### Plug-in jobs, secrets and hooks have limits
- A plug-in job that edits the text of many photos in one call (a long caption for thousands of photos) is refused with a message when the edits would add up to more than 64 MB of text, instead of risking the app running out of memory.
- A plug-in can keep at most 256 secrets of its own; one it already keeps can still be changed, and deleting one makes room.
- A secret you type into a plug-in's Settings page is now deleted when the plug-in is removed with its data, even if the plug-in being removed no longer lists that setting.
- A plug-in's program-end, folder-watch and timer hooks can remove photos (to Recently Deleted) when the plug-in is allowed to, as they can already import, crop and edit.
- When a photo a plug-in job edited has left the library by the time the job ends, the job's summary now says so, instead of saying the photo changed.
- If the list of removed plug-ins whose secrets still need deleting is damaged, the app keeps it as `secrets-forget.json.damaged` next to the original and says so in the log, instead of overwriting it.
