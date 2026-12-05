## Fixes

- **Assisted Culling reports that Eyes Open was not scored:** the answer already carried why the face model gave no eyes-open value (not downloaded, unusable, or failed on some photos), but the dialog threw it away. A message now names the reason; the scores themselves are unchanged. The text is in every language. Auto Orient's answer also gives each photo that was not turned a reason (`notApplied`).
