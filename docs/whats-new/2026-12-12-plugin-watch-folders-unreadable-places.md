### Plug-in watch folders no longer repeat files after a hiccup
- A watch on a folder that couldn't be read when the app started (a share not mounted yet, a card not in) no longer hands the plug-in every file already in it once it can be read; only files that arrive after that first look are new.
- A subfolder that can't be read for a while (a share that dropped, a permission change), or a file that can't be examined at one look, no longer makes its files new again when it comes back, also when it couldn't be read at the first look. The plug-in's log says once that part of the folder can't be read.
- A folder with more than 50,000 matching files or 200,000 entries is too big to follow: nothing is reported while it is (the plug-in's log says so), and the files a later whole look shows for the first time are taken as already there instead of being handed over as new.
- More than 10,000 settled files waiting for a busy plug-in no longer drop the excess for good; later looks offer them when the plug-in has room.
- A call that fails or never starts (the app is quitting, the folder moved, the plug-in stayed busy), and settled files discarded when a watch is changed or stopped, are now said in the plug-in's log with the number of files.
- Plug-in watch folders leave out hidden entries the way Auto Import and tethered capture do (the system's hidden flag as well as a leading dot).
