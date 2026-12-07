## Library

- **Validate DNG Files no longer calls a healthy DNG damaged when it cannot read it the way the check needs:** a DNG whose raw data uses a coding the check does not read (GoPro GPR's VC-5, Blackmagic's lossy DCT tiles, an unknown compression, an image over the size limits) was reported as damaged ("raw data unreadable"); it is now listed as unverifiable. A DNG with the DJI Mavic 3 short strip byte count is read the way the decoder reads it, so its own checksum matches. A digest tag that is the wrong size is reported as malformed, not as absent.
