### Exporting a video clip over MCP or the command line
- A video clip exported to a movie no longer says it was written without an image size when nobody asked for one: the default 3000 px picture size is never applied to a movie.
- The MCP `export` tool, the command line and the headless backend decide that default in one place, and an export remembers (for Export with Previous) the folder and size it really used.
