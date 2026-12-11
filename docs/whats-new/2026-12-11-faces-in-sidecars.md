### Face names and ignored faces in XMP sidecars
- Named faces, ignored faces and face boxes you drew are now written to the photo's XMP sidecar as standard MWG regions, so years of naming survive a damaged catalog, a re-import or a move to another app (issue #1799).
- An ignored face is written as `IgnoredFace` and read back as ignored; reading a sidecar that leaves out faces you ignored keeps them ignored instead of letting them be detected again.
