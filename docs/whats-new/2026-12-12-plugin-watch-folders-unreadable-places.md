### Plug-in watch folders no longer repeat files after a hiccup
- A watch on a folder that couldn't be read when the app started (a share not mounted yet) no longer hands the plug-in every file already in it once it can be read; only files that arrive after are new.
- A subfolder that can't be read for a while (a share that dropped, a permission change), or a file that can't be examined at one look, no longer makes its files new again when it comes back. The plug-in's log says once that part of the folder can't be read.
