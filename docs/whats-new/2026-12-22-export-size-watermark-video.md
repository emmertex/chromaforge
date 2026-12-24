### Export does what it was asked, or says so
- A size given with an export preset now replaces the preset's own size, however the preset states it.
- A graphic watermark is read once when the export starts, so moving or saving the file during a batch no longer leaves later files unmarked.
- The Export dialog writes a DNG at full size; a lossy DNG scaled by a command now gives a cropped photo the size asked for.
- A video clip can be previewed again, and exporting it says which choices a movie does not take: watermark, output sharpening, size and photo metadata.
- A PSD past 30,000 px a side is refused before it renders, and sizes that would have written a 1 px file are refused.
- OpenEXR and AVIF exports report the creator and partial capture dates correctly.
