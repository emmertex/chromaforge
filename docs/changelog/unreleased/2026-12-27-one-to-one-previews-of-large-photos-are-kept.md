## Fixes

- **1:1 previews of photos more than 8192 pixels long are kept after a restart**, and one that can't be saved counts as failed.
  - Build 1:1 Previews now saves the previews of photos more than 8192 pixels long, such as 45 and 61 megapixel cameras in some shapes and medium format. Before, they were gone after a restart.
  - A photo whose preview can't be saved, for instance because the disk is full, now counts as failed instead of built.
