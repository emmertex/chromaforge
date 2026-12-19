### Downloads stop at their limit and don't keep a file that filled the disk
- An update's download is now refused when its release states a size larger than an update may be, instead of taking
  that size as its limit. A download that runs out of disk space no longer keeps its partial file, so freeing space
  and trying again works; other interrupted downloads still resume.
