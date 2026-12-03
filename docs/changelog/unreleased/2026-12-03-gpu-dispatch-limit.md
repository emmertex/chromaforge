## Fixes

- **One extremely wide or tall image no longer retires the graphics card for the session:** a render needing more workgroups along one axis than the device allows (about a million pixels on a side on most cards) was handed to the device, which rejects it as a validation error; that was read as a failed device and the GPU was replaced and eventually switched off. The render is refused up front as over the device's limit and redone on the CPU, as an oversized buffer already is.
