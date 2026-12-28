## Fixes

- **A picture that fails to draw no longer stays loading**, and no longer keeps others from being drawn.
  - If something goes wrong while a picture is being prepared for the screen, the app reports it and carries on. Before, that picture stayed loading, and after a few such failures no more pictures were drawn.
