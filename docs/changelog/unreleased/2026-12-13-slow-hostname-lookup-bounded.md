## Fixes

- **A slow hostname lookup no longer holds up the other paired devices:** a manual device address whose hostname was slow to resolve kept the periodic check of every paired device waiting until the system resolver gave up, 10 to 60 seconds, so the "tried every minute" check slipped without notice. The lookup now gets 3 seconds, a few stuck lookups at most are left running, and an IP address is used without a lookup. A check that finished after the device was unpaired no longer leaves a stale address entry behind.
