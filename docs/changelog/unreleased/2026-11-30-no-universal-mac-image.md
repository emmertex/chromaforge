## Packaging

- **No universal macOS disk image:** releases ship only the Apple silicon (`-macos-arm64.dmg`) and Intel (`-macos-x64.dmg`) images. The universal one was kept through 26.48 so installs of 26.47 and earlier could update; those have all had their way over (#1269). The download page now lists both Mac images when it can't tell which chip a Mac has.
