### Under a memory limit, a job started while memory is short gets a smaller share
- On Linux with a memory limit (a container, a systemd service, a Flatpak), a large job started while the app's own memory-stall figure is high now gets half of its usual room, or a quarter when the stalls are severe, and the refusal says so.
- Without a limit nothing changes on Linux, and nothing changes on macOS (the system's reading is shown but not acted on), Windows or Android (no reading). On a Mac the system reports memory trouble about two minutes after it begins, too late to matter to a job.
