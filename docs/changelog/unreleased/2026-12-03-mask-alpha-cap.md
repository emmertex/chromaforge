## Fixes

- **A photo listing very many masks can no longer exhaust memory:** the render kept every mask's full-size plane up to 8 GiB (more than most computers have; 85 masks of a 24 MP photo), and on the web build the limit wrapped to nothing so only 16 masks were ever kept. The limit is 4 GiB on desktop (44 masks of a 24 MP photo) and 512 MiB on 32-bit targets.
