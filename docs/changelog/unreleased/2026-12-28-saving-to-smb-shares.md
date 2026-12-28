## Fixes

- **Saving to SMB shares on macOS:** video and time-lapse export, tethered capture, device sync, camera profiles, denoised pictures, Immich and model downloads, plug-in file writes and the AI search index asked for a full flush to disk, which an SMB share refuses, and did not fall back as the catalog does, so they could fail or go unsaved (#1407).
