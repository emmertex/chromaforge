## Fixes

- **DNG rewrite keeps unapplied OpcodeList1 opcodes:** a DNG with a linearization table whose OpcodeList1 holds opcodes the app cannot apply (unknown, `TrimBounds`, past the cost budget) no longer loses them when written again; the ones it applied are not written twice.
