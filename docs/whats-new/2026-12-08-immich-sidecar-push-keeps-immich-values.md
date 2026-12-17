### Immich XMP sidecar push no longer overwrites what Immich has
- Push XMP Sidecars sends a field only when your settings send that field to Immich and the photo has a value for it. A favourite you set on your phone stays, a photo with no stars or no caption no longer clears Immich's rating or description, and fields set to "From Immich" or off are not written.
- The capture time keeps the time zone Immich holds for the photo.
- A tag Immich refuses now counts as a failed photo, and the sidecar panel counts failures that stopped the run, instead of reporting "Pushed" for a run that failed.
- A mistyped target (for example `ids` given as text) is refused instead of pushing every linked photo.
