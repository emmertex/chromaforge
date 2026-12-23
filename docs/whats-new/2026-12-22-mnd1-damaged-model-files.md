### Clearer errors for damaged AI model files
- An AI model folder whose `config.json` is damaged, too large or not a plain file is now reported as that, instead of as "model files not found".
- The SAM 3 and OWLv2 text vocabulary is checked when the model loads, so a vocabulary that is not the CLIP one, or a damaged `merges.txt`, is refused with the file and line named.
- Very long prompts for AI masks and describe no longer slow the app down: only what fits in the model's token window (32 for SAM 3, 16 for OWLv2) is processed.
- Model weight files with a malformed index (impossible sizes, too many entries, a folder or pipe in place of the file) are refused with an error.
