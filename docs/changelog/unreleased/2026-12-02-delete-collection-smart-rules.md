## Fixes

- **Deleting a collection and smart collections:** a smart collection that tested the deleted collection with "isn't" matched every photo afterwards, so the excluded photos came back into it (and Delete, Export or Remove on that view acted on them). A rule that names a collection that no longer exists now makes the smart collection list no photo, and Undo restores both.
