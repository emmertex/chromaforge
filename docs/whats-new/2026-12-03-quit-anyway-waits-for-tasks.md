### Quit Anyway waits for tasks to stop
- Quit Anyway now asks running tasks to stop and waits up to 5 seconds for them before it saves and closes the library, so a task still writing can no longer be cut off mid-write. If the wait passes half a second, the prompt shows a spinner and names what is still stopping; Esc and clicks do nothing until the app ends.
