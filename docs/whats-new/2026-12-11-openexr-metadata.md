### OpenEXR exports carry the copyright, capture date and position
- An OpenEXR export now writes the photo's copyright (as the file's owner), caption, capture date and time zone, GPS position, and exposure time, f-number and ISO into OpenEXR's standard header attributes, which Nuke, Resolve and Blender show. The **Metadata** choice and **Remove Location** govern them as for every other format.
- What OpenEXR has no place for, such as the title and keywords, is still named per file in the finished export.
