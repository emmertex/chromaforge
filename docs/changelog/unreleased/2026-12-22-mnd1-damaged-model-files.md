## Fixes

- **Damaged AI model files:** a `config.json`, `vocab.json`, `merges.txt` or `.safetensors` file that is damaged, oversize or not a plain file is refused with an error that names the file and the problem, rather than reported as missing or read without a limit. Prompts for AI masks and describe are cut to what the model reads before they are tokenized, so a very long prompt no longer stalls the worker.
