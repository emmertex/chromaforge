### Blown highlights keep their brightness when a raw's colour is applied
- A highlight so bright that the camera's colour matrix pushed a channel past what a number can hold came out black in a raw's decoded picture; it now stays at the brightest value the picture can hold, as it already did in the other decoders.
