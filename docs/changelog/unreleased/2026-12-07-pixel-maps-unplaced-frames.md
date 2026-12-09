## Fixes

- **Files of unknown crop mode no longer touch the maps:** a Nikon file whose recorded window is not its own frame, or cannot be read, is neither corrected by a camera body's hot pixel or dust map nor added to it, and the refusal is named `unplacedFrame`.
