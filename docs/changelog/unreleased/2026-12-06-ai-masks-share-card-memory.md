## Performance

- **AI masks share the graphics card's memory budget:** the Subject and scene models' weights and each photo's AI run count in the card's render budget, so a render and an AI run on one card wait for room instead of running the card out of memory. On a card whose memory size is known, the budget starts from the share of it batch work may use, so a 12 GB card fits an export render and an AI run side by side (#1955).
