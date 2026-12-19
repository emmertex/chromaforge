### Prints, contact sheets and book exports say when the computer runs short of memory
- The Activity row of a print, a contact sheet or a book export now says "Low memory on this computer" while the system reports memory trouble.
- Where the computer reports it reliably (Linux with a memory limit, such as a container or a service), critically short memory pauses the job for up to 30 seconds in all, saying "Paused: low memory"; ✕ ends the pause. It then carries on. A Mac shows the note but never waits: its report comes too late to help. A Windows PC or an Android device gives no report, so its row says nothing.
- A job stopped for memory (switched off for now) writes nothing and says so.
