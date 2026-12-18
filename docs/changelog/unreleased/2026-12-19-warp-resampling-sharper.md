## Develop

- **Lens corrections, straightening and perspective resample sharper:** the one resample behind the crop, straightening, lens and perspective corrections and colour-fringe correction uses a clamped Catmull-Rom filter instead of a bilinear one, keeping about 92 % of the fine detail of the same picture left in place where bilinear kept about 80 %, with no halo at hard edges. New process V15; edits on V1–V14 are unchanged until Update to Current Process. On the GPU the new filter follows in a later change: until then a frame that reads between pixels is sampled on the processor.
