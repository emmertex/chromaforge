### Distro packages can turn the updater off
- Setting `<PREFIX>_DISABLE_UPDATES=1` turns off the start-up update check and greys out **Help ▸ Check for Updates…**, which says why when you hover it. Package managers (the Nix package sets it) own updates there.
