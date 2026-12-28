## Import, export and formats

- **Move and Copy keep a raw and its JPEG together:** when names clash they take the same new number, and Move keeps the original when a copy can't be confirmed.
  - When the destination already has a file of the same name, a raw and its companion JPEG now take the same new number, so the JPEG keeps the raw's name.
  - Move keeps the original, and says why, when its sidecars can't be looked for, when a copy can't be confirmed, or when the import can't be saved. A copy that could not be removed after a failure is named in the message.
  - After a Move that stopped between a raw and its JPEG, the JPEG left on the card is marked as a duplicate and not imported as a second photo, when the library already holds the same bytes as the raw's companion under the same file name (so not when that import was renaming files). The file stays on the card.
