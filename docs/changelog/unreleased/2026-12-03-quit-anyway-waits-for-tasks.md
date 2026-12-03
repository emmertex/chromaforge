## Library

- **Quit Anyway waits for tasks to stop:** it asks running tasks to stop and waits up to 5 seconds before saving and closing the library, with a spinner naming what is still stopping after half a second. Control, CLI and MCP requests during the wait get a "shutting down" error, and the log names any task still running when the wait ends. If the window draws no frames (minimised or hidden) and the wait can't end, a watchdog ends the app a few seconds after the timer; that last resort skips the usual save on exit.
