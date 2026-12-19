## Library

- **Faces in XMP sidecars:** named faces, ignored faces and face boxes you drew are written to the sidecar as MWG regions (an ignored face as `IgnoredFace`), so they survive a lost catalog; reading a sidecar keeps the faces you ignored (issue #1799).
