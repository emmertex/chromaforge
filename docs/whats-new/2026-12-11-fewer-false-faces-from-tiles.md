### Fewer false faces in face detection
- Face detection looks for small faces (group photos) in overlapping tiles of each photo. A face found only there now needs a much surer detector score (0.95) and FaceMesh's confirmation, so foliage, windows, chimneys and clothes are far less often taken for faces. Faces found in the whole photo are judged as before (issue #1794).
