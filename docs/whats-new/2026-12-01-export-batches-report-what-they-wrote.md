### Exports that stop part-way still report what they wrote
- A scripted or MCP export that is cancelled part-way, or a script's export that stops at a photo that fails, still lists the files it wrote before stopping, marks those photos exported and hands them to plug-ins, and says it stopped (`stopped`). Before, the result was only an error and the files already written went unrecorded.
