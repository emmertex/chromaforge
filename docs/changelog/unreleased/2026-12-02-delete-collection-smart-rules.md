## Fixes

- **Deleting a collection and smart collections:** a smart collection that tested the deleted collection with "isn't" matched every photo afterwards, so the excluded photos came back into it (and Delete, Export or Remove on that view acted on them). "Isn't in" a collection that no longer exists is now unknown, so such a smart collection lists nothing; an "any of" group still lists the photos of the other collections it tests, and Undo restores both.
