## Updater and security

- **Download caps:** `Client::download` took a stated `size` as its only cap, so the updater's `MAX_DOWNLOAD_BYTES` applied only when the (unsigned) feed gave no size. The cap is now the smaller of `size` and `max_size`, the updater refuses a stated size above `MAX_DOWNLOAD_BYTES` before asking for the file, a download refused by its cap keeps no `.part`, and a write that fails for a full disk or quota deletes the `.part`. The in-loop cap for bodies without a length is now tested.
