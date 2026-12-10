# Security Policy

Treat all external inputs as hostile: raw/image files, metadata/sidecars, catalogs, ML models, paths, CLI args, JSON control requests, and MCP commands.

## Supported Versions

Only the latest release and `main`.

## Reporting

**No public issues for vulnerabilities.**

- Use GitHub private vulnerability reporting (*Security → Report a vulnerability*).
- If unavailable: contact maintainers privately; post only a minimal non-exploitable summary publicly and request a private channel.
- Coordinated disclosure: fix lands before advisory; ~1 week acknowledgement target; credit given unless anonymity requested. Hold PoCs/exploits until coordinated.

## Report Contents

- Version/commit/artifact, OS/arch, build profile (desktop/web), feature flags.
- Component/path, security impact, required attacker access.
- Exact repro steps, expected vs. actual behavior, clean-checkout status, workarounds.
- Sanitized crash logs, backtraces, sanitizer output, resource metrics (strip credentials, personal paths, private photos).

## Malicious Test Files

- Never attach harmful/non-redistributable files publicly. Share format, size, hash, effect, provenance (synthetic/fuzz), and repro command first; transfer privately with maintainers.
- Committed regression tests must be minimized, stripped of personal/proprietary data, legally redistributable, and document expected failure behavior.

## Scope

- Image/raw decoding (DNG, TIFF, HEIF, JPEG, etc.) and EXIF/XMP/sidecar parsing.
- Resource exhaustion: decompression bombs, oversized dimensions, integer overflow, OOM, unbounded recursion, hangs.
- Catalogs and third-party library imports (e.g., Lightroom).
- Filesystem/import/export: path traversal, symlinks, unsafe overwrite/move.
- ML models (denoise, faces, masks): download, verification, unpacking, inference.
- Engine command validation, serde, control channel, MCP server/bridge.
- WASM build, GPU resource validation, driver-facing inputs.
- Dependencies, CI, packaging, signing, checksums, release integrity.

Non-security bugs: use standard issue/PR flow.

## Current Limitations

- Control channel (`--control PORT`): loopback-only, requires token from settings folder ([control-protocol.md](docs/control-protocol.md) → Authentication). Enable only when needed.
