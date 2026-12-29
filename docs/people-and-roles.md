# People and roles in masks

Ported from OneSlips' fork. People masks can bind to a named person or role so masks follow subjects across photos.

- **By name:** `{"kind": "people", "parts": ["Clothes"], "who": {"name": "Alex"}}` selects the face named `Alex` (faces numbered left-to-right).
- **By role:** `"who": {"role": "Bride"}` resolves via `people.setRole {role, person, scope}` (scope: folder + subfolders by default, album, date range, or photo list; most specific wins). Manage with `people.roles` and `people.clearRole`.
- **Anchored gradients:** `anchor: {"to": "people" | "subject" | {"who": …}, "shape": …}` places a linear/radial gradient over the target's face-estimated bounding box.
- **Resolution:** Presets, Paste, Paste from Previous, and Sync resolve per photo. `masks.recompute {id | ids, force?}` recomputes roles/names plus Object/Describe selections (requires SAM model). Missing name/role falls back to everyone (reported).
- **UI:** Masking panel → People component → *Who* picker (everyone / name / role) and *Set Role…* (folder binding).

## Privacy

- Roles and appearance examples live only in library `people.json` (never written to sidecars, XMP, exports, or network). The file may be as large as a sixteenth of the computer's memory (at least 256 MB); a change that would pass that is refused.
- `people.forget {person}` and `people.forgetAll` delete them; face names and recognition data remain under `faces.*`.

## Not ported

- Appearance-based recognition (clothes, hair, face proportions) without a named face.
- Remembered objects ("concepts"), SMART-5 overlapping per-person silhouettes, and the Masking panel thumbnail tree.
