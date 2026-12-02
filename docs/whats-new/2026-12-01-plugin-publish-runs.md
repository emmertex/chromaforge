### Plug-in publish services set up once per publish
- A plug-in's publish service can be told when Publish Now starts and ends, so it signs in or opens the remote album once, and writes the gallery's index or closes the album once, instead of on every photo.
- If the service can't start, nothing is sent or removed and each photo shows why; photos waiting to be removed stay listed for the next publish. If its last step fails, the photos it sent stay published, and Publish Now's message turns red and says why. The address the service gives for the collection shows in the message when Publish Now finishes.
- It is told the publish ended also when you stop it.
- The Local Gallery example plug-in now publishes into a folder you choose on its Settings tab, and writes its index once per publish.
