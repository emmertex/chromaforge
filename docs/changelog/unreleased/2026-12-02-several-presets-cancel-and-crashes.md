## Fixes

- **Export with Several Presets:** cancelling a run now interrupts the photo being exported (its render or encode gives up at its next step) instead of waiting for it to finish; the files already written stay.
- **Export with Several Presets:** a decoder crash on one photo is now that photo's error for each preset; the run goes on with the other photos, marks the exported ones and runs the plug-in hooks. The shared decode now runs under the same crash guard and memory limit as the export itself, and a cancel ends its wait for memory.
