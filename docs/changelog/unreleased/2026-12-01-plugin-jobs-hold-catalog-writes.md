## Plug-ins

- **Plug-in jobs can change the catalog:** a job's `metadata.setStandard` and `library.add` calls are held until it ends and applied as one undo step named after the command and the plug-in. A failed or stopped job applies none of them, and a photo you changed meanwhile is skipped and named.
