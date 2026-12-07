## Interface

- **Quitting while a plug-in works:** the quit prompt names each running plug-in job or program wait, says what quitting does to it, and follows it as it ends. Quit Anyway tells plug-ins it is a shutdown (`job.stopReason` answers `"shutdown"`, `program.end` gets status `quit`) and gives each two seconds to reply before the app stops waiting; a program a plug-in started is never ended. The app's log file says what happened to each.
