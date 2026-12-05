## Performance

- **AI masks share the graphics card's memory budget:** the Subject and scene models' weights and each photo's AI run count in the card's render budget, so a render and an AI run on one card wait for room instead of running the card out of memory and falling back to the processor (#1955).
