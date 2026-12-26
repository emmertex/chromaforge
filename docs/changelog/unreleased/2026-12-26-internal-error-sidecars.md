## Fixes

- **Sidecar writes survive the reopen after an internal error:** writes still waiting for saved edits are made from the reopened catalog instead of being forgotten, and none is made from the damaged one.
