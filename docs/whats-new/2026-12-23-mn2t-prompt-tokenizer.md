### Text prompts read the same way everywhere
- The text prompts of AI masks and object detection are tokenized exactly as the search box is: a start or end marker typed into a prompt is ignored, text is lower-cased one character at a time, and a very long word keeps all its letters instead of being cut after 256.
- A prompt or search text that does not fit the model's window (32 tokens for SAM 3, 16 for OWLv2, 77 for search) is cut as before, and the cut is now written to the log.
