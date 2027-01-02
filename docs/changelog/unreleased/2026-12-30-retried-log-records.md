## Fixes

- **Importing an older library** no longer drops the changes that follow a change which had to be written twice after a failed write.
  - Opening a library already handled this. Every reader of the change log now follows one rule, and a restore counts such changes when it works out where a backup stands.
