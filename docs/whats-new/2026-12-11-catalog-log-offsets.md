### Safer catalog saving on a stalled drive
- On a network share or drive that stalls, the catalog no longer counts changes as saved when its log writer never wrote them, and a delayed log cut can no longer run after the catalog gave up on it.
