### Immich sync: switching a field on no longer overwrites your edits, and one-way keywords keep the other side's own
- Turning on a field that was off (or editing a field set to "From Immich") no longer lets the next sync replace your catalog value with Immich's.
- Keywords set to "To Immich" or "From Immich" now pass along only what changed. Tags added in the Immich app are no longer removed on every sync, and keywords only the catalog has are no longer deleted by a "From Immich" run.
- A keyword marked "don't include on export" that also exists as an Immich tag stays on Immich; the second sync no longer removes it.
