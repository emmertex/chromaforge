## Performance

- **Subject and scene masks run on the graphics card:** the Subject / Background model (BiRefNet_lite) and the EoMT scene model run on wgpu (DirectX 12, Vulkan, Metal) with the app's own kernels, one model per card, with the CPU (candle) as the fallback. Masks match the CPU run (matte IoU 0.99999 to 1.00000 on 20 real photos).
