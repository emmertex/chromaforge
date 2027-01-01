## Library

- **Metadata removed elsewhere:** reading a sidecar now clears a title, keyword list, label, rating or similar field that another app removed from it, instead of keeping the old value. It is one undo step.
  - Only a field the sidecar had when the app last read or wrote it. A sidecar that another tool rewrites from scratch counts as removing those fields. Photos last synced by an earlier version are covered after their next read or save.
