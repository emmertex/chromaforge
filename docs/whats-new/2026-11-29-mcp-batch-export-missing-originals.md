### MCP batch exports go on past a missing original

- A headless export of several photos (the MCP `export` tool, `<cli> run`) no longer stops at a photo whose original is missing: it is listed with its error in `files` and the other photos are still written. A single-photo export that fails is still an error.
