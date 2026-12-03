## Fixes

- **A Canon CRW whose coded data stops before the picture does is refused:** the reader used to fill in the missing end of the picture with values made up from zero padding and open it as if it were whole. A CRW that opens normally is unaffected.
