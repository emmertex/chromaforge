### Immich, plug-in and update downloads get the model downloads' fixes
- A server whose name doesn't resolve no longer holds up Immich, plug-in, map or update requests past the connect
  timeout, and Cancel works while the name is looked up. Redirects to a relative address (`../file`, `?page=2`) go
  where the server meant, and numbers a server sends with a sign (`+5`) are refused rather than read. On Windows,
  sending a request no longer risks repeating part of it when the network is slow.
