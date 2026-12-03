## Fixes

- **A `.cube` look with an empty input range is refused, and Auto B&W copes with broken pixels:** a LUT whose `DOMAIN_MAX` was not above `DOMAIN_MIN` (or by less than a millionth, or by more than a number can hold) loaded as a step function that mangled the picture; it is now rejected with a message. The automatic black-and-white mix returned NaN sliders for a photo holding an infinite or NaN pixel; such pixels are left out of the measure.
