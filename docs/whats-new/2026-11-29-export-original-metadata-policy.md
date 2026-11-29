### Original and DNG exports follow the metadata setting

- An Original export's sidecar and a DNG's embedded XMP now carry only the metadata the **Metadata** choice includes; under **None** they no longer leak the title, creator, keywords or location.
- An original whose own file embeds metadata the choice leaves out is refused, with JPEG or TIFF offered instead.
