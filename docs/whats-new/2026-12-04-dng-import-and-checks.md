### DNG import and checks
- A DNG the app cannot render (a compression it does not read, an unusable interleave, or a GoPro GPR it cannot decode) is no longer imported as an editable raw that fails at its first render; it shows its embedded preview.
- A Nikon D1X or D1H DNG made with Adobe's DNG Converter now reports the size it develops at in the library, and a DNG with a tiny or out-of-area default crop reports its whole picture area.
- Validate DNG Files lists a healthy DNG it cannot read the way the check needs (GoPro GPR, Blackmagic lossy tiles, unknown compressions, very large images) as unverifiable instead of damaged, and reports a digest tag of the wrong size as malformed.
- Convert to DNG no longer refuses a raw whose green channel clips below its stated white level.
- Update DNG Preview & Metadata protects the raw data of every directory it can read, however many entries it has, and refuses a file that declares more.
