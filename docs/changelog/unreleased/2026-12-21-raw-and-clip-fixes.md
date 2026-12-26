## Fixes

- **One photo with impossible metadata no longer stops an import:** a focal length, f-number or raw white point out of range is left out, and the other photos come in.
- **Blown highlights no longer come out black** in some raws.
- **A portrait clip that can't be decoded keeps its shape** in the Library.
- **A file changed while it's imported is read again** at the next scan.
- **A clip that is a pipe or a device is refused** instead of making the import wait for ever.
- **A clip with no length** is listed without a duration and shows its usual poster frame.
