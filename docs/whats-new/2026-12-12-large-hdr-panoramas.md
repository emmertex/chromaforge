### Large panoramas and HDR panoramas merge
- Choosing a projection for a panorama or HDR panorama of many photos no longer stops with a "not enough memory" message (issue #2238). The memory needed was overestimated: every photo of an HDR panorama was counted at once, though its brackets are merged one at a time, and the largest possible panorama was counted, though its size follows the memory left.
- When the photos are too many to fit in memory at full size, the merge reads them at a smaller size and says the result is smaller because of memory, instead of refusing.
