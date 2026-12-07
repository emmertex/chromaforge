## Fixes

- **Sky, Landscape, People, Subject and Background masks follow a flipped photo:** with Flip Horizontal or Vertical on, the optional scene and Subject models were shown the already-flipped photo and their selections were then flipped a second time, so the automatic masks came out mirrored. They now see the photo as it was shot, like the depth model, and turning a flip on or off no longer runs the models again.
