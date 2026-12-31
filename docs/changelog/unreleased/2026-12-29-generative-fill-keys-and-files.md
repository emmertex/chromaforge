## Fixes

- Generative Fill keeps your saved API keys when the keys file can't be read, and says what is wrong with a key instead of using another one.
  - A save replaces the file whole. A key in an environment variable that isn't a key is reported, as is a mock server setting the app can't use; nothing is sent in either case.
- A filled area is matched fully to the colour and brightness around it.
  - New fills only; existing ones look as they did.
- Generative Fill's preview file for scripts is only written to new files, and follows the MCP export folder.
