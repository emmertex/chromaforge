## Fixes

- **Film Dust off really is off:** the filled-in picture was kept in the cache under the key of the plain resample, so after turning Film Dust off (or changing it) the view kept showing the dust removed, and disagreed with an export. The plain resample and the dusted copy are now cached separately.
