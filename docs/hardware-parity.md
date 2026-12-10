# Hardware parity

Platform hardware support vs. Lightroom. Sources: [gpu-pipeline.md](gpu-pipeline.md), [display-profiles.md](display-profiles.md), [denoise.md](denoise.md), [ai-masks.md](ai-masks.md), `crates/gpu`, `crates/engine/src/devices.rs`, `crates/ui-egui/src/panels/second.rs`.

| Feature | Target | macOS | Windows | Linux / BSD | Web | Status |
|---|---|---|---|---|---|---|
| GPU display & editing | Metal / DX12 | wgpu Metal: geom, resize, blur, WB, NR, guided filter, dehaze, masks, finish; CPU fallback/render | DX12 default (Vulkan opt-in, #136) | Vulkan (equivalence verified on AMD Radeon 8060S RADV) | CPU only (no WebGPU) | 🟡 defringe, spots, heuristic masks, long brushes, high-bit exports on CPU |
| GPU export | ✅ | ✅ (24 MP ~0.3 s vs ~1.2 s CPU) | ✅ | ✅ | — | ✅ (Intel iGPU black-export fix #78) |
| AI on GPU / neural engine | Metal / DirectML / Core ML | Denoise GPU/CPU; SAM 3 Metal (candle); faces CPU/GPU | Denoise CPU/GPU | Denoise CPU/GPU | — | 🟡 no Core ML / Neural Engine / DirectML |
| HDR (EDR) display | ✅ macOS EDR, Win HDR | ⬜ (table predates 2026-10-14; see Remaining) | ⬜ | ⬜ | ⬜ | ⬜ (`LR-VIEW-HDR-DISPLAY`) |
| Monitor profile | Auto per display, follows window | 🟡 manual/per-screen | 🟡 | 🟡 | — | 🟡 macOS & X11 (`_ICC_PROFILE_n`/colord) follow window; Wayland first colord only; Windows first WCS registry profile only |
| Second window / monitor | ✅ Classic | ✅ (`⌘F11`) | ✅ | ✅ | — | ✅ (Classic secondary-window keys missing) |
| Pen pressure / tilt | ✅ pressure size/flow | ⬜ winit lacks tablet pressure | 🟡 winit touch force (untested) | ⬜ winit lacks X11/Wayland tablet | 🟡 pointer force | 🟡 Brush ▸ Pen Pressure where winit reports force; no tilt |
| Trackpad gestures | Pinch zoom, pan | ✅ pinch, 2-finger pan | 🟡 winit | 🟡 | 🟡 | ✅ macOS |
| Card readers / cameras | ✅ eject after import | ✅ mounted DCIM volumes | ✅ | ✅ | — | 🟡 no eject-after-import check, no MTP/PTP phones |
| Tethered capture | ✅ Classic (Canon/Nikon/Sony/Leica) | ⬜ | ⬜ | ⬜ | — | ⬜ |
| Printers | ✅ Print module, ICC | ⬜ contact-sheet PDF only | ⬜ | ⬜ | — | ⬜ |
| Control surfaces | Plug-ins (MIDI/Loupedeck) | Surface engine ([control-surfaces.md](control-surfaces.md)): profiles, pages, tool-follow, dial feel/accel, 1 undo/turn, multi-select, HUD, Settings ▸ Controls SVG layout, Actions Ring, pairing; Logitech MX Creative Console & Loupedeck+ via Chromaforge Logi plugin; TactileBridge import | Same (verified) | Engine/protocol (no Logi Options+) | — | 🟡 MX Creative Console ✅; Loupedeck+ untested; no MIDI / Tangent |
| Multi-core CPU | ✅ | ✅ worker pools, parallel JPEG & import copy | ✅ | ✅ | 1 thread | ✅ |
| Memory pressure | Managed | ✅ budget + `crates/sysmem` (`malloc_zone_pressure_relief`) | ✅ budget | ✅ budget (+ glibc trim) | — | ✅ |

## Score & Remaining Work (Opus 5.5 Agent Hours)

**Estimated readiness: ~40%** (24 MP exposure drag: `3.9 ms` GPU vs `22–42 ms` CPU; NR drag: `18 ms` vs `301–471 ms`).

| Work | Hours | Notes / status |
|---|---:|---|
| HDR display (EDR / Windows HDR / Wayland) | done (2026-10-14, #47; GPU HDR 2026-10-21) | Vendored `egui-wgpu` (`vendor/egui-wgpu`) `Rgba16Float` scRGB/EDR (`wgpu::DisplayHdrInfo`), paper-white UI, GPU float loupe; X11/XWayland stays SDR (no protocol). Wayland (`apps/app/src/wayland_hdr.rs`, `crates/hdrmeta`) reads compositor headroom (`extended_target_volume`) or falls back to `Rgba16Float` BT.2100 PQ (`CHROMAFORGE_HDR_HEADROOM`, `CHROMAFORGE_HDR_PAPER_WHITE`, default 203 cd/m²). `chromaforge --hdr-probe`. Verified: Win11 RTX 4090 (12.9×), KDE KWin 6.7.5 RADV (1.4×), GNOME 50.1 / Mesa 26.2.6 RX 7900 XTX PQ (700 cd/m²), macOS M1 Max XDR. |
| Per-monitor profile (Windows & Wayland) | 2–4 | Needs multi-monitor setup |
| Pen pressure (macOS & Linux tablets) | 3–8 | Needs winit tablet events or pure-Rust tablet layer + hardware |
| Remaining GPU stages (defringe, spots, masks) | 10–20 | |
| Tethered capture hardware verification | 5–15 | Pure-Rust PTP (`nusb` USB, PTP/IP, sim) built; needs Canon/Nikon/Sony bodies |
| Printing with colour management | 15–25 | Needs printers |
| Neural-engine / DirectML AI inference | 10–20 | Depends on model choice |
| Control surfaces (MIDI & Tangent) | 10–20 | Pure-Rust MIDI / public Tangent docs; needs hardware |
| **Total** | **90–170 h** | Beta core (HDR + monitor profile + pen pressure): 20–40 h |
