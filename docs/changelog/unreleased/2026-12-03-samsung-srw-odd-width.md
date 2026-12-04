## Fixes

- **Samsung compressed SRW files whose width is not a multiple of 16 decode their last columns:** the 32773 coding left the last few columns of every row zero (and shifted the rows after the first), and a picture under 16 pixels wide came out empty; the rows are now decoded in whole blocks and trimmed to the stored width, as the 32770 coding already did. Widths that are a multiple of 16 (every Samsung body) are unchanged.
