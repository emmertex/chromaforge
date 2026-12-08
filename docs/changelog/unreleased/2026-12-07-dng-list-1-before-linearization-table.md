## Fixes

- **OpcodeList1 runs before the LinearizationTable:** a DNG with both read its raw-value opcode list on samples the table had already mapped. The reader now applies the list to the stored samples and then the table (the order the opcode module documents), and the DNG writer, which stores the samples past the table and no table, no longer writes a list it has already applied. Files with only a table or only a list are unchanged. The order is taken from the module's own contract; the DNG specification was not available to check it against.
