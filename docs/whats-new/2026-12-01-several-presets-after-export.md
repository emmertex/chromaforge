### Export with Several Presets: plug-ins and Previous Export
- A run of several presets now makes its photos the Previous Export source, and a script, the CLI or an agent that runs it (`export.runPresets`) gets your plug-ins' export post-processing, as with a single export. It also takes a `pluginDestination` for the whole run, and reports what the plug-ins did in `plugins`.
- Export with Previous still repeats the last single export: a run of several presets has no single set of options to repeat.
