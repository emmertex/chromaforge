## Fixes

- **LUT monitor profiles show correct colours:** with an XYZ LUT profile (as calibration tools such as DisplayCAL can make), previews were strongly yellow and dark, because the profile's 3×3 matrix was skipped. The colour management library `moxcms` is updated to 0.9.3, which applies it. Soft proofing and printing through such profiles are corrected too.
