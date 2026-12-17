# Tethered capture

Two modes under **File ▸ Tethered Capture**:
- **Studio capture**: watches a folder written by a camera's own utility or card reader; imports new files with session develop/metadata presets, keywords, naming, and collection, displaying the latest shot in loupe. Requires no drivers/permissions.
- **Native tethering**: direct PTP over USB or PTP/IP over Wi-Fi; downloads shots into the session folder and imports identically.

## Commands & device targets

- Commands (UI, control protocol, MCP): `tether.cameras`, `tether.connect {device}`, `tether.capture`, `tether.camera`, `tether.camera.set {setting, value}`, `tether.liveView`, `tether.disconnect`.
- Device strings: `usb` (first PTP camera), `usb:<bus>:<address>`, `ptpip:<host>[:port]` (default port 15740), `sim`, `sim-nikon` (built-in simulators).

## Native tethering capabilities

- Opens PTP session, reads `DeviceInfo`.
- Remote capture (`InitiateCapture`, if supported) + automatic download of shutter-triggered shots (`ObjectAdded` events); optional delete-from-card.
- Tether bar readouts/menus: shutter speed, aperture, ISO, white balance, exposure compensation, battery.
- "Same as previous" develop mode: copies previous shot's develop settings to each new shot.
- Live view: uses Nikon live-view ops when advertised by the camera.
- Status: verified only against `sim`/`sim-nikon`; Canon EOS, Sony, and Fujifilm bodies generally require vendor capture extensions (camera-triggered `ObjectAdded` downloads still work; UI directs to Studio capture when remote capture is unavailable). Any connection failure reports the reason and suggests Studio capture.

## Platform notes

- **Linux**: packages install `/usr/lib/udev/rules.d/70-<app_id>-ptp.rules`:
  ```
  SUBSYSTEM=="usb", ENV{DEVTYPE}=="usb_device", ENV{ID_USB_INTERFACES}=="*:060101:*", TAG+="uaccess"
  ```
  From source: copy `packaging/linux/70-{app_id}-ptp.rules.in`, run `sudo udevadm control --reload && sudo udevadm trigger`, reconnect. Unmount `gvfs-gphoto2-volume-monitor` if device is busy.
- **macOS**: `ptpcamerad` claims USB cameras; quit Photos/Image Capture, set Image Capture "Connecting this camera opens" to "No application", or run `killall ptpcamerad` immediately before connecting.
- **Windows**: WPD/MTP driver blocks direct USB access; bind the still-image interface to `WinUSB` (e.g. via Zadig) for native USB tethering (revert in Device Manager to restore MTP), or use Wi-Fi PTP/IP.
- **Wi-Fi (PTP/IP)**: enable camera's PC remote Wi-Fi mode on same LAN and connect to `ptpip:<camera-ip>`.

## Sources

ISO 15740 / PIMA 15740:2000, USB Still Image Capture Device Definition 1.0, CIPA DC-005 (PTP/IP), public vendor registries/opcodes. No GPL code (e.g. libgphoto2) was read.
