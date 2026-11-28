## Import, export and formats

- **Videos in publish and web galleries:** publish services upload a clip's movie (read from the export's temporary file, up to 2 GB; a longer one fails with what to do), not the 0-byte `bytes` a video export leaves; a web gallery renders a clip's poster frame with its edits as its image (`export::prepare_still`) instead of an empty file under the image's name.
