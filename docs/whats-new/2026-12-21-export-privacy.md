### Export privacy
- Export and publish file names no longer carry what the export leaves out of the file: a naming tag for a keyword, place or other value removed by **Remove location info**, a private location, **Remove person info**, "don't include on export" or the **Metadata** choice now gives nothing, and the export says which tags it left empty. With **Copyright Only**, for example, `{date}` is empty too. **Rename Photos** is unchanged.
- An **Original** export of a video clip is refused when its location can't be ruled out, including a clip that can't be decoded, and any clip while the library has a private location. An original photo is checked against private locations using every position its file states.
- A raw **DNG** exported under a metadata choice without camera information no longer writes the camera's make and model tags.
- An **Original** export with **Remove person info** now warns that names stored inside the file are copied as they are.
- An **Original** photo whose position you cleared is no longer copied when the file still states that position only inside its IPTC location-created or location-shown fields.
