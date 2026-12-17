### A big import keeps the app responsive
- Skin and teeth detection for hundreds of photos works through one short queue, two photos at a time, with one row in the activity list (issue #1973).
- The photo you are looking at goes first, and a newer request for a waiting photo replaces its older one.
- Memory stays steady while a large batch imports.
- Stop all in the activity list stops every background task at once, and a stopped import finish stays stopped after a restart.
