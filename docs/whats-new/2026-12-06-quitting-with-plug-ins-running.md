### Quitting while a plug-in works tells it, and gives it a moment
- The quit prompt names each plug-in still working and what it is doing, and says that quitting tells it the app is shutting down and gives it a few seconds to finish; a program a plug-in opened keeps running.
- A plug-in that finishes while the prompt is open leaves it at once; with nothing left, the prompt says so and Quit still quits.
- After Quit Anyway each plug-in has two seconds to finish. One that does keeps what it saved; one that doesn't is left behind and its unsaved changes are dropped, and the app's log says which.
