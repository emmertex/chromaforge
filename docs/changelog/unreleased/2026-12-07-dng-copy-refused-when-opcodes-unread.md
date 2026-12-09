## Fixes

- **A DNG is no longer written from opcode lists that were not read whole:** converting, exporting as DNG (all but lossy), Enhance, HDR, focus stack and Pixel Shift merges and flat-field correction refuse a source whose opcode list was cut at the 4096-opcode cap or truncated, with a message naming the file and the number of opcodes lost (`RawError::OpcodesUnread`, `MergeError::OpcodesUnread`), instead of writing a copy that silently lacks them. A list of exactly 4096 opcodes is still carried whole.
