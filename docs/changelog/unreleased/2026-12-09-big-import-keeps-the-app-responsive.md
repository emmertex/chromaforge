## Fixes

- **A big import keeps the app responsive:** skin and teeth analyses queue behind one activity row and run two at a time, instead of one thread per photo, so memory stays steady during a 240-photo import. Stop all stops every background task (#1973).
