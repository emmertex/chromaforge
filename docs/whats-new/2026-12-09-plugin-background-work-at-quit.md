### Quitting also tells plug-ins' queued and background work
- The quit prompt names a plug-in's queued work once, however many pieces it has, and says the pieces not yet started are lost.
- A plug-in handling new files from a watched folder or running its timer is named with the other plug-ins, and Quit Anyway gives it the same few seconds to finish.
- Once quitting has begun, no watched folder or timer starts a plug-in again.
