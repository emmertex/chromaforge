## Fixes

- **Sourceless Clone / Heal spots are picked on one picture:** every such spot used to resample the whole source to 512 px to choose its source. The picture is now made once per render. Measured on a 24 MP source (M1, test profile): the planning step with 8 such spots 126 ms before, 17 ms after; with 1 spot 16 ms both. The sources chosen are the same.
