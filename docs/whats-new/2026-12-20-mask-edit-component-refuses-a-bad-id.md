### mask.editComponent refuses an id that is not a mask id
- `mask.editComponent` with an `id` that is given and is not a mask id (a string, a negative number, or one past the largest mask id, which used to be read as a small mask) is an error, as in the engine's mask commands; leaving `id` out still means the selected mask.
