## Fixes

- **Catalog log bookkeeping on a stalled or failing drive (#1638):** a log cut or rewrite that timed out before the log thread started it no longer runs later behind the catalog's back; one already running is waited for. When the log thread stops, changes it never wrote are no longer counted as saved, and a cut past the log's end is logged instead of passing silently.
