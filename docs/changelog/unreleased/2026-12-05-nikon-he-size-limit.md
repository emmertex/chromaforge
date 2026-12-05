## Import, export and formats

- **Nikon High Efficiency raws are limited to 64 Mi pixels again:** a header naming a larger picture is refused as too large before anything is allocated. The earlier fix pass had raised the ceiling to 2^30 samples, which let a 16 MB file ask for several GB.
