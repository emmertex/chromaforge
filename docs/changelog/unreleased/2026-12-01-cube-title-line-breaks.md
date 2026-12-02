## Fixes
- A line break in a photo's file name, or in the title given to an exported `.cube` look, can no longer write extra lines into the file (it could change how the look applied or make the file unreadable). Control characters become spaces and double quotes are dropped, the same for every `.cube` the app writes.
