## Fixes

- **Open in Immich with an http:// server:** the published badge, the Metadata panel's **Open in Immich** and **Create an API key on the server…** open the page when the Immich account was connected at an `http://` address, instead of doing nothing; only a connected account's server (or the address typed into the connect form) is allowed, and every other link still opens only over https (#2326).
