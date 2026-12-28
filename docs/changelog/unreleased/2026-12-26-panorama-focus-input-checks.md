## Develop

- **Panorama and focus stack refuse photos that don't belong together**, and Fill Edges, Boundary Warp and mostly black photos work better.
  - Raw files and rendered photos (or photos from different cameras or colour profiles) are no longer blended into one panorama or focus stack, which gave wrong colour; the app says why instead.
  - A panorama of photos whose exposure data is damaged, or whose lens correction list could not be read whole, is refused with a message instead of made wrong.
  - Fill Edges now shows with Auto Crop on: the crop no longer cuts off what was just filled.
  - Boundary Warp no longer leaves a dark line along the edges.
  - A panorama with a photo pointing straight up or down keeps the whole of it.
  - A panorama is never larger than the megapixels asked for.
  - Mostly black photos (night skies, black backdrops) can be aligned: their black no longer counts as their brightness.
