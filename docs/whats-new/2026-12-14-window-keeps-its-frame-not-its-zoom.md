### A zoomed window is remembered as the frame it fills
- The app now remembers each window's frame (size and place) exactly as it is, including when you zoom it to fill the screen with the green button or by double-clicking the title bar. It no longer saves a separate "zoomed" state, so the saved frame always follows the window.
- Restoring windows (at launch, when a library opens, when displays come back) sets the frame only. A window that was zoomed opens at the frame it filled, not zoomed, and zooming or un-zooming it again works as the system always does.
- A window that was zoomed on a display that is unplugged now returns to that display when it is plugged in again, even when the system re-arranged the displays that stayed so that the window's old place still overlaps one of them.
