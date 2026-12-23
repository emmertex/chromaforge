### Object selection on tall photos
- Object selection with SAM 2.1 on a photo more than four times taller than it is wide (a narrow crop or a tall panorama) now gets its colours prepared the way the model expects, so the mask is no longer found on wrongly normalised pixels.
- A click outside the photo, or a box with no area once cut to the photo, is now refused with an explanation instead of producing a meaningless mask.
- A SAM 2 model folder whose config.json is for another input size than 1024 pixels is now refused when it loads, with a message, instead of giving masks of the wrong size.
