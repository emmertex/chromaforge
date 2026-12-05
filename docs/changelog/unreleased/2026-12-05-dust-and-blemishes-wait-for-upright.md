## Fixes

- **Remove Dust, Find Blemishes and Object clicks on old masks no longer use a frame without the pending Upright:** with an automatic Upright mode and no stored analysis, the render solves the Upright per photo but the frame positions were converted through had none, so heal spots and blemishes were displaced by the whole correction and dust positions were learnt wrong into the body-wide dust map. The photo is now left out (listed with the reason in the job's errors), and an Object click on a not-yet-attached mask is refused.
