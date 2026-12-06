## Merge

- **A stray infinite pixel in a float frame is cleaned before the frame is shrunk for a merge preview:** it used to be averaged into every output pixel its kernel reached, and then read as the brightest value in all of them.
