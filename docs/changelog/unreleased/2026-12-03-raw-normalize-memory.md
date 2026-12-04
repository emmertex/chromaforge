## Fixes

- **A raw too big for memory reports it instead of crashing:** developing a raw whose picture is near the one-gigasample limit allocated its normalized copy (and the float copy for lens-correction opcodes) without a check, so a machine short of memory aborted the app instead of showing "not enough memory to develop this raw". Both buffers, and the demosaiced picture, are now reserved with a check; a picture whose size is over the limit reads "this raw is too large to develop", and only a machine that cannot give the memory reads "not enough memory to develop this raw".
