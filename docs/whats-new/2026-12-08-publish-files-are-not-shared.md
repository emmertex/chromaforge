### Publish: removing a photo never takes another file with it
- SFTP publish now removes only the sidecar files it wrote with a photo. Before, removing a photo also deleted a file with the same name and an `.xmp` extension on the server, whether or not publishing had written it.
- Hard Drive publish no longer treats a file as a photo's own when another photo of the collection is published under that name. Two photos with the same export name and identical renders get `a.jpg` and `a-2.jpg`, so removing one no longer removes the other's file.
- A `publish.json` with more than 256 services or 10,000 collections in one service is now refused with a message and left as it is, instead of being cut down and saved.
