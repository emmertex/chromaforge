### Plug-in jobs change the catalog as one step
- A plug-in's background job can now set photo info (`metadata.setStandard`) and add files to the library
  (`library.add`). Its changes are held until it ends, then applied as one undo step named after the command and the
  plug-in, so a batch tool no longer leaves one undo step per photo. A job that fails or is stopped changes nothing and
  says how many changes it dropped; a photo you edited yourself while it ran is skipped and named. Plug-in authors: the
  job's later calls see its held edits in `photo.inspect`; the limits and details are in `docs/plugins.md` (Jobs).
