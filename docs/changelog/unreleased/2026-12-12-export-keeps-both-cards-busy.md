## Performance

- **Exports with two graphics cards keep them busier:** each photo now takes a card when it is ready for it. Before, it held the card while the processor prepared the photo (AI mask analysis, tone analysis), so other photos queued behind an idle card. The exported pixels are the same.
- Sky, Subject and Background masks have their edges snapped on the graphics card at full size, and raw files are demosaiced on both cards. Pictures match the processor's to within rounding.
