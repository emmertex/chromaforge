# Android

## Status

| Stage | State |
|---|---|
| `aarch64-linux-android` (`cargo xtask android check`, in `ci --fast`) & `x86_64-linux-android` (pre-release) | ✅ |
| App host (`apps/android`, NativeActivity; JNI `crates/android-host`) | 🟡 Emulator: SAF import, Develop, persistent library; status-bar insets TODO |
| APK / AAB packaging (`cargo xtask android package`, `RELEASE_ANDROID=false` disables) | ✅ arm64-v8a + x86_64 APKs, universal AAB |
| Play Store upload | Not started |
| P2P catalog sync (`crates/peer`, `crates/sync`, [sync.md](sync.md)) | 🟡 Pairing/sync implemented; untested on real devices |
| Modern touch layout (`crates/ui-egui/src/modern.rs`, `view.modernLayout`) | 🟡 Photo-first Develop, slim Library, swipe/long-press, predictive back, insets, `touch.histogram`; tested on Waydroid; TODO: pinch in adjust mode, Crop/Masks touch UIs |

## Architecture

- **Host:** `NativeActivity` (no GameActivity/C++). One Java subclass (`packaging/android`) handles SAF pickers, intents, IME, and links.
- **Dirs:** `lcc_brand::set_platform_dirs` called first (no `env::set_var`). Settings in internal data; library in `Android/data/<android_package>/files/<library>`.
- **Intents & DnD:** `VIEW` (`content://`), `SEND`/`SEND_MULTIPLE` (`image/*`), `singleTask` (`onNewIntent`), window drag listener (`requestDragAndDropPermissions`). Staged off UI thread → `nativeOpened` → queued to `raw_input` dropped files.
- **HEIC:** `heif` feature on by default (`lcc-heif`); `--no-default-features` disables.
- **mDNS:** `WifiManager.MulticastLock` (`CHANGE_WIFI_MULTICAST_STATE`) held `onCreate`..`onDestroy` for `crates/peer`.
- **IME:** 1×1 transparent `View` + `InputConnection` forwards `commitText`/`setComposingText`/`finishComposingText`/`deleteSurroundingText`/Enter/Backspace to `nativeIme` → `lcc_ui_egui::soft_keyboard`. `setKeyboard(show)` called only on state change.
- **Fonts:** Reads up to 12 faces (≤ 32 MB each, ≤ 64 MB total) from `/system/fonts` (`theme::set_system_fallbacks`).
- **Prefs:** Flushed within seconds (`apps/android/src/prefs.rs`) since `on_exit` isn't guaranteed.

## Storage & Builds

- **Two builds (`cargo xtask android package --store github|play`):**
  - `github` (default for APK): declares `MANAGE_EXTERNAL_STORAGE` / `requestLegacyExternalStorage`. Reads `primary:<path>` in place.
  - `play` (always used for `--aab`): omits `MANAGE_EXTERNAL_STORAGE`. `allFilesAccessDeclared` is false; picked folders are always copied and don't sync in place.
- **Linked folders:** Copied folders keep `takePersistableUriPermission` (up to 16), rescan every 4 s in foreground, copy stable non-hidden files atomically.
- **Camera roll (`file.addCameraRoll` / `Host::camera_roll`):** Requests `READ_MEDIA_IMAGES` (13+) / `READ_MEDIA_VISUAL_USER_SELECTED` (14+) / `READ_EXTERNAL_STORAGE` (<13). Queries MediaStore `DCIM/Camera/…` (plus Files table by extension for CR3 if All Files Access is held).
- **Watching (`cameraRollWatch` in `ui.json`):** Polls on open, foreground, and every 5 min (`camera_roll::watch_tick`). Imports new paths in place silently (skipped if import/scan/sync active).
- **Staging & Cleanup:** Non-local/scoped files copy to `<external data>/Incoming/{Picked,<folder>}` (URI→path cached; progress via `nativeCopyProgress`/`nativeCopyEnded` in `apps/android/src/copies.rs`, cancellable every 8 MB). `apps/android/src/staging.rs` deletes unreferenced files > 1 day old on startup.

## Memory

- **Budget (`lcc-engine/src/memory.rs`):** 1/8 RAM (`AUTO_SHARE`, vs 1/4 desktop) for decoded sources/previews. `memory::shares` caps GPU pool, stage caches, zoom tiles, grid thumbnails, render workers (floor for 3 GB, ceiling for 16 GB; total < 1/5 RAM). Max window 3072 px (6144 desktop).
- **Trim (`onTrimMemory`/`onLowMemory` → `nativeTrim` → `lcc_android_host::trim`):** Immediately frees recycled GPU buffers + `mallopt(M_PURGE_ALL)` via `lcc_sysmem`. Next frame (`LccApp::trim_memory`) drops tiles/caches/other sources; at level ≥ 20 (background) drops active source, stops preview build, caps grid textures to 48.

## Toolchain & Disabled Features

- **Targets:** `aarch64-linux-android`, `x86_64-linux-android`.
- **NDK:** r28c (min API 28 / Android 9), via `ANDROID_NDK_HOME`, `ANDROID_NDK_ROOT`, or `~/Android/android-ndk-*`. Only C dep is `ring`.
- **Disabled:** Delete from Disk (`Session::trash = None`), USB tethering (unsupported), in-app updater, `audio-out` (`cpal`/`oboe`).
- **Shared code rule:** Android is `unix`. Use `target_os = "linux"`, never `all(unix, not(target_os = "macos"))`.

## Packaging & Releases

```sh
.github/scripts/install-android-ndk.sh
.github/scripts/install-android-sdk.sh   # JDK 17+, SDK 36, build-tools 36
rustup target add aarch64-linux-android x86_64-linux-android
cargo xtask android package [--abi arm64] [--abi x86_64] [--split] [--aab] [--store github|play] [--version-code N]
```

- **No Gradle:** `xtask/src/apk.rs` runs `javac`+`d8`, `aapt2`, `cargo build --profile dist`, `zipalign -P 16`, `apksigner` (or `bundletool`+`jarsigner` for `--aab`).
- **Version code:** `X·10⁶ + Y·10⁴ + Z·100 + 50` (`-rcN`/`-betaN` → `N` in `01..49`; `51..99` reserved for Play re-uploads via `--version-code N`).
- **Signing:** `ANDROID_KEYSTORE`, `ANDROID_KEYSTORE_PASSWORD`, `ANDROID_KEY_ALIAS` (default `upload`), `ANDROID_KEY_PASSWORD`. Falls back to `<target>/android/debug.keystore` (rejected by Play).
- **CI (`release.yml` `android` job):** Runs on `gpu0` unless `RELEASE_ANDROID=false`. Uses `ANDROID_KEYSTORE_BASE64` secret if set, else shared cache debug key.
