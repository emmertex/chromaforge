# Packaging

`cargo xtask package` renders `brand.toml` templates into `target/package/` and (without `--render-only`) builds release binaries, `chromaforge-cli` man page, bash/zsh/fish completions (from `chromaforge-cli --help`), and icons. `release.yml` runs per-OS scripts.

| Format | Script | CI | Notes |
|---|---|---|---|
| AppImage (+ `.zsync`) | `packaging/linux/package.sh` | `release.yml` (Ubuntu 22.04, glibc 2.35) | CI runs `--version` and checks update info; bundles `libxkbcommon`, `libxkbcommon-x11`, `libxcb-xkb` in `usr/lib/chromaforge/` via `$ORIGIN` RPATH (`apps/app/build.rs`) |
| `.deb`, `.rpm` | `packaging/linux/package.sh` + `nfpm.yaml.in` | `release.yml` | Requires `nfpm`; Vulkan/EGL, X11/Wayland runtime deps |
| `.tar.gz` (FHS) | `packaging/linux/package.sh` | `release.yml` | Input for Flatpak bundle |
| Flatpak bundle | `packaging/linux/flatpak-bundle.sh`, `flatpak/<app_id>.yml.in`, `.bundle.yml.in` | `release.yml` | Installed & smoke-tested in CI; not on Flathub |
| macOS `.dmg` | `packaging/macos/package.sh` | `release.yml` (`arm64`, `x64`; universal ended after 26.48.x, #1269) | Bundles CLI symlink + craft-fonts; ad-hoc signed only unless signing/notarization secrets set |
| Windows `.msi` | `packaging/windows/package.ps1`, `app.wxs.in` | `release.yml` (`x64`), `windows-arm64.yml` (install/uninstall) | Unsigned unless `sign.ps1` secrets set |
| FreeBSD `.tar.gz` | `packaging/freebsd/package.sh` | `release.yml` / `freebsd.yml` | `--dry-run` works on any OS (`packaging-lint`) |
| Web (static) | `packaging/web/package.sh` | `release.yml` | Hosting notes: `packaging/web/HOSTING.md` |

- **Versions:** `vYY.WW.B` (ISO week-year, ISO week, build number; [`versioning.md`](versioning.md)).
- **Desktop integration (Linux/FreeBSD):** `<app_id>.desktop`, catalog/preset MIME types, `<app_id>.metainfo.xml.in`, PTP udev rule. Validated by `packaging-lint.yml` (`desktop-file-validate`, `appstreamcli`, Flatpak manifest parity). `cargo xtask install` installs under `~/.local`.
- **AppImage desktop entry:** With `APPIMAGE` set, app writes `<app_id>.desktop` (rendered by `apps/app/build.rs` with `Exec=` → image) and icons to `~/.local/share` (`apps/app/src/desktop_entry.rs`) unless already installed.

## Single-binary app + CLI

Packaged builds ship one engine binary; `main` runs `lcc_cli::main_with` (`apps/cli`) before window/GPU/log init when invoked as `chromaforge-cli` / `chromaforge-cli.exe` (case-insensitive) or with `--cli` as arg 1 (previously 231 MB CLI + 239 MB app on Linux x86_64 26.46.3).

| Platform | `chromaforge-cli` implementation | Source |
|---|---|---|
| Linux tarball / `.deb` / `.rpm` / AppImage | Relative symlink `usr/bin/chromaforge-cli` → `chromaforge` | `stage_binaries` (`packaging/env.sh`), `nfpm.yaml.in` |
| Flatpak | Symlink `/app/bin/chromaforge-cli` → `chromaforge` | `flatpak/<app_id>*.yml.in` |
| FreeBSD | Relative symlink `bin/chromaforge-cli` → `chromaforge` | `stage_binaries` |
| macOS | Relative symlink `Contents/MacOS/chromaforge-cli` → app binary (covered by `codesign --verify --strict --deep`) | `packaging/macos/package.sh` |
| Windows `.msi` / portable zip | ~0.5 MB console launcher `chromaforge-cli.exe` spawning `chromaforge.exe --cli …` inside a kill-on-close job object (external editors stay outside job) | `apps/cli-launcher`, `crates/winjob`, `packaging/windows/package.ps1` |
| Nix | Symlink to wrapped `chromaforge` | `nix/package.nix` |

- **Name sensitivity:** User symlinks must keep the exact name `chromaforge-cli` (e.g. `ln -sf …/Contents/MacOS/chromaforge-cli ~/.local/bin/chromaforge-cli`). A tool that resolves the link first (`realpath`, `readlink -f`, Python's `Path.resolve()`) starts the app instead: put `--cli` first (`Chromaforge --cli run …`). An option the app doesn't know then fails with a line naming `chromaforge-cli` and `--cli`, ahead of the app's usage text, and the app's `--help` lists both.
- **Headless Linux deps:** Hard-links only `libc`, `libm`, `libgcc_s`, and loader; X11/Wayland/xkbcommon/EGL/GL/Vulkan are dlopened only by the GUI window (verified in bare arm64 Ubuntu chroot, 2026-11-21).
- **Overhead:** Negligible (`--version`: 1.25 ms vs 1.21 ms; `commands --json`: 28.2 ms both; ~+1 MB peak RSS, arm64 Linux median of 50).
- **Updates:** CLI calls `lcc_updater::mark_command_line_tool` so macOS bundle CLI never updates over the app.
- `app-cli` binary stays separate for dev, tests, `xtask`, `cargo xtask install`, and `cargo xtask package`.

## Symbols & crash logs

- Linux, FreeBSD, macOS strip binaries (on macOS after `lipo` and before signing; saves ~40 MB/arch, ~11 MB compressed DMG on 26.47.1 arm64). Windows MSVC uses separate unshipped `.pdb`.
- `RUST_BACKTRACE=1` on packaged binaries lacks function names; panic messages and `file:line` still write to `chromaforge-panics.log` (`lcc_engine::guard::install_hook`).

## Gaps

1. **Flatpak permissions (2026-10-11):** Manifests use `--share=network` (maps/geocoding/Immich/publish/SFTP/IPP/PTP-IP/downloads) and `--device=all` for USB tethering (CI Ubuntu 24.04 Flatpak 1.14 rejects `--device=usb` which needs Flatpak ≥ 1.15.11). Override: `flatpak override --user --nodevice=all --unshare=network <app_id>`.
2. **Flatpak filesystem:** Only `xdg-pictures` granted; other paths require portal picker.
3. **Tethering udev rule:** `packaging/linux/70-{app_id}-ptp.rules.in` (USB `06/01/01`, `TAG+="uaccess"`) installed to `/usr/lib/udev/rules.d/` by `.deb`/`.rpm`/tarball; AppImage/Flatpak/source users install manually ([`tethering.md`](tethering.md)); no FreeBSD devd or Windows WinUSB shipped.
4. **Distribution & metadata:** Not on Flathub, APT/RPM repos, Homebrew, winget, or FreeBSD ports; `brand.toml` `homepage`/`repository` are placeholders.
5. **Other distros:** No Snap, no Arch `PKGBUILD` (Nix flake is community-maintained, not in CI).
6. **Installer testing:** Signing/notarization depend on CI secrets; only Windows arm64 MSI and Flatpak/AppImage have install smoke tests.
7. **Fonts:** Releases set `CRAFT_FONTS_REQUIRED=1`; local `package.sh` without `CRAFT_FONTS_DIR` ships without CJK glyphs and doesn't warn.
8. **User manual:** `docs/manual-site/` is not bundled (only README + licences in `share/doc/chromaforge`).
