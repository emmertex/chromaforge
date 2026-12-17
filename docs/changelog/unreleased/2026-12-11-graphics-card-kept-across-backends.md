## Fixes

- **Chosen graphics card kept across DirectX 12 and Vulkan:** a card chosen in Settings ▸ Performance while the app drew with one graphics system was reported as "isn't there" after a restart on the other, while the app still rendered on that same card. The saved card, second card, AI device and face-model device now match the same physical card on either backend (#1711).
