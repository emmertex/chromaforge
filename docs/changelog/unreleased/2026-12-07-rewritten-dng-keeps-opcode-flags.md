## Fixes

- **Rewritten DNGs keep their opcodes' flags and versions:** the optional and preview-only flags and the version word of every opcode in a DNG's opcode lists are written back as read (only one kind kept its optional flag before, and a newer specification's opcode was rewritten as 1.3); `DNGBackwardVersion` follows the required opcodes only.
