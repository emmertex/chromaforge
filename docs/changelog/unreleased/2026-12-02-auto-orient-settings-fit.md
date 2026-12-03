## Library

- **In-app Auto Orient classifier fitting:** Settings ▸ AI Models now includes an Orientation classifier section that displays classifier status and metadata and runs `ml.orientation.fit` asynchronously in the background (with cancellation via the activity stack and `ml.orientation.clear` to remove fitted weights); triggering Auto Orient (AI) before fitting now prompts with a button to open Settings ▸ AI Models (#1832).
