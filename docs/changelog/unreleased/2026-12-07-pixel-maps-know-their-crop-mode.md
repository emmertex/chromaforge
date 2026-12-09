## Fixes

- **Hot-pixel maps are per place on the sensor:** the body's pixel map records the origin of the stored frame on the sensor (Nikon's maker note) and is only applied to, and learnt from, photos at that place; an older map without the field matches by size as before and takes the first stated origin. One map is still kept per body, so a second crop mode of one body does not yet learn its own pixels.
