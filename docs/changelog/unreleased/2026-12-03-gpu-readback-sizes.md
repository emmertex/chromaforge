## Fixes

- **A readback whose sizes don't fit fails that one render instead of retiring the graphics card:** a readback longer than its buffer, or part lengths whose total overflows, were recorded as a failed device (the card was replaced, and after five of them switched off). They are checked arithmetic now and a failure of the render only, redone on the processor with the card kept.
