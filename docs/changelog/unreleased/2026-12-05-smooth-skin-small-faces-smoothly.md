## Fixes

- **Smooth Skin's finest band no longer jumps at 58 px between the eyes:** a face just under 58 px had half of the blur wanted for its finest detail and one just over it twice that (the narrowest blur there is, applied whole), so a preview that grew past 58 px changed in a step. The share of the narrowest blur now grows smoothly with the face and reaches 1 at about 82 px (where the blur wanted is that narrow); faces larger than that render as before, faces between 58 and 82 px a little less softened. The CPU and GPU renderers use the same share.
