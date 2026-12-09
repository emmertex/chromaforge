## Fixes

- **Lossy DNG and gain table maps:** a lossy DNG made from a raw with a gain table map (Apple ProRAW) keeps the map only when the picture shows the whole active area; a cropped picture no longer carries a map positioned on the uncropped one. Merge, profile and lossy exports now decide this in one place (`ProfileLook::for_picture`).
