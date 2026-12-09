## Fixes

- **Locked-ratio crop edges reach the photo's edge:** an edge drag that has to slide the frame sideways no longer stops short.
- **Very large photos render on the CPU instead of half blue:** no GPU buffer is allowed past 4 GiB, which the shaders can't index on Metal.
- **XMP stem sidecars on Windows:** files of one stem share their sidecar's owner whether their folder is written with `\` or `/`.
- **User presets sharing an id:** both are kept when presets are read, the later under a new id.
- **Remote AI Denoise server:** its settings never print the shared token in logs.
- **Faster:** library search by camera, lens, file name and keyword; Select by Flag, Rating or Label; EXIF orientation; HDR deghosting; panorama blending; display-profile conversion uses a chunk of scratch memory per thread instead of a copy of the image.
