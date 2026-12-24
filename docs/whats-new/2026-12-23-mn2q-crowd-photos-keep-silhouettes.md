### People masks and Retouch keep every silhouette in a crowd photo
- On a photo with 63 or more faces, the per-person silhouettes (SAM 2.1) used to fail and the masks fell back to the
  estimate from the faces. Each person's clicks are now limited to the model's click cap by marking only the nearest other
  faces as "not this person".
- Describe selections (SAM 3) now report a mask that was found but could not be read back as an error instead of "nothing
  found".
