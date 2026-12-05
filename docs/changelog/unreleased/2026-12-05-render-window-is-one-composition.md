## Fixes

- **One rule for how far a zoomed-view window grows:** the drawing code and the engine's region gate each grew the window by their own list, so they could disagree, and a generated patch lying in the ring of film dust or Defringe was cut. One function now grows the window: the reach of the stages after the spots, then every spot, Auto Mask stroke and patch the window touches held whole, then Defringe's ring and the patches in it, then film dust's. A window that cannot be held is drawn as the whole frame, cut back to the request.
