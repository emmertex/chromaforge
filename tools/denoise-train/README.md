# AI Denoise training tools

Offline tooling for training the upstream project's own AI Denoise model. Not part of the product: Python and
PyTorch only train; the result is an ONNX file the app's pure-Rust runners read (`crates/denoise`). Never commit
weights or data; keep them in a scratch folder outside the repository.

## Data and licences

- **Pictures:** clean, low-ISO (≤ 400) Bayer raws from [raw.pixls.us](https://raw.pixls.us/) whose site licence is
  **CC0** (public domain). `fetch_rpu.py` verifies each file's SHA-256 and records it in `sources.csv` (URL,
  camera, ISO, licence) — the model's data credit.
- **Noise:** synthetic Poisson-Gaussian sensor noise, calibratable from your own photos with `calibrate_noise.py`;
  stores numbers only (per ISO: `variance = a · mean + b`), never pictures.
- Not used: RawNIND (dataset CC BY-SA 4.0, published weights GPL-3.0), SIDD, FiveK, DIV2K and other research-only
  sets.

## Steps

```text
python -m venv <scratch>/venv
<scratch>/venv/Scripts/pip install torch --index-url https://download.pytorch.org/whl/cu128
<scratch>/venv/Scripts/pip install numpy onnx onnxscript

# the app's own raw decoder, as a small helper (not a workspace member)
CARGO_TARGET_DIR=<target> cargo build --release --manifest-path tools/denoise-train/rawdump/Cargo.toml

python fetch_rpu.py --out <scratch>/data --rawdump <target>/release/lc-denoise-rawdump
python calibrate_noise.py --rawdump <...> --out <scratch>/noise/camera.json --sample 200 <photo folders>   # optional
python train.py --data <scratch>/data --out <scratch>/run1 --steps 160000 --duty 0.75
python export.py --ckpt <scratch>/run1/final.pt --out <scratch>/model --rawdump <...>
```

`export.py` writes `model.onnx` and `denoise-model.json` (SHA-256, size, licence, data credits) and runs the app's
installation self-test on them (`rawdump selftest`). Install via Settings ▸ AI Denoise ▸ **Install from file…**.

## The model

`model.py`: U-Net (widths 32-64-128-256-512, ~7.8 M weights) for the `bayerToRgb` contract: RGGB planes
`[1, 4, t, t]` → camera RGB `[1, 3, 2t, 2t]`, on the input's scale (gain `none`). Only operators the app reads:
3 × 3 / 1 × 1 convolutions with LeakyReLU, 2 × 2 max-pooling, 2 × 2 transposed convolutions, channel
concatenation into a convolution, and a final depth-to-space.

Training target: the clean raw with every 2 × 2 cell binned into one RGB pixel — no demosaicing needed, half the
noise again. Patches are darkened by a random exposure and re-mosaicked, then noise is added for a shot-noise
coefficient spread from ~ISO 50 to beyond ISO 100 000.