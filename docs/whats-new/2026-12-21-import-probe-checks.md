### Importing: a file changed while it is read is noticed, and odd clips and white points no longer cause trouble
- A photo or clip that is edited in place while the app is importing it is read again at the next scan, instead of being kept with the details of the version that was read.
- A video clip that is a pipe or a device rather than a file is refused with a message instead of making the import wait for ever.
- A clip imported from disk no longer waits in the background for its colour information to be read, as clips imported from other sources already did not.
- A clip with no length is listed without a duration instead of with a duration of zero.
- A raw file with a damaged white point no longer stops every other photo imported with it from being added.
