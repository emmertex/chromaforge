### Plug-in installs and removals no longer clash over ids
- Installing a plug-in is refused, naming the file, when its module file already holds another plug-in or a pixel filter, instead of replacing it.
- Removing a plug-in by id when a pixel filter has the same id now removes neither and tells you to remove one by its file; before, it removed the filter.
