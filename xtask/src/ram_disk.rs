//! Test temporary files on a RAM disk (`docs/ci.md` → RAM disk), on macOS. The engine and catalog tests spent their
//! time waiting for the drive to flush (the engine tests about 200,000 times a run); on a RAM disk every flush is still
//! made and costs next to nothing.
//!
//! The disk is made for one run's tests and detached when dropped. An interrupted run leaves it attached: the next run
//! that tests anything detaches those of ours whose process is gone. Only a blank `ram://` image that `hdiutil info`
//! reports at the device just attached is ever formatted, and once it is mounted it is detached by its mount point,
//! never by a device number that macOS may since have given to another disk. A command that fails means no RAM disk.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::Value;

/// The most it can hold, in 512-byte sectors (8 GB). Memory is taken only as it is written: a run used under 0.5 GB.
const SECTORS: u64 = 16_777_216;
/// With less memory than this free, the tests keep their usual temp folder.
const MIN_AVAILABLE_MB: u64 = 4096;
/// The packages whose tests get it (measured: `docs/ci.md` → RAM disk).
const FLUSH_BOUND: &[&str] = &["lcc-catalog", "lcc-engine"];
/// A volume of ours is this and the id of the process that made it.
const NAME: &str = "xtask-ram-";
/// Set to `0` to leave the tests' temp files where they are.
const SWITCH: &str = "XTASK_RAM_DISK";

/// One `ram://` disk image, as `hdiutil info` reports it.
#[derive(Debug, PartialEq)]
struct Image {
    path: String,
    devices: Vec<String>,
    mounts: Vec<String>,
}

/// The RAM images in `hdiutil info -plist`, converted to JSON.
fn parse_images(json: &str) -> Result<Vec<Image>, String> {
    let value: Value = serde_json::from_str(json).map_err(|e| format!("hdiutil info: {e}"))?;
    let images = value["images"].as_array().ok_or("hdiutil info: no list of images")?;
    let field = |entity: &Value, key: &str| entity[key].as_str().map(str::to_owned);
    Ok(images
        .iter()
        .filter_map(|image| {
            let path = image["image-path"].as_str().filter(|p| p.starts_with("ram://"))?.to_owned();
            let entities: Vec<&Value> = image["system-entities"].as_array().into_iter().flatten().collect();
            let devices = entities.iter().filter_map(|e| field(e, "dev-entry")).collect();
            let mounts = entities.iter().filter_map(|e| field(e, "mount-point")).collect();
            Some(Image { path, devices, mounts })
        })
        .collect())
}

/// The device `hdiutil attach -nomount` printed.
fn device_of(printed: &str) -> Option<&str> {
    let device = printed.split_whitespace().next()?;
    let number = device.strip_prefix("/dev/disk")?;
    (!number.is_empty() && number.bytes().all(|b| b.is_ascii_digit())).then_some(device)
}

/// Whether `device` is the blank RAM image of `sectors` just attached: nothing else is formatted.
fn is_blank(images: &[Image], device: &str, sectors: u64) -> bool {
    images.iter().any(|i| i.path == format!("ram://{sectors}") && i.devices == [device] && i.mounts.is_empty())
}

/// The process that made the volume mounted at `mount`, when it is one of ours. macOS adds " 1" and so on to a name
/// that is taken.
fn owner(mount: &str) -> Option<u32> {
    let mount = Path::new(mount);
    if mount.parent() != Some(Path::new("/Volumes")) {
        return None;
    }
    let name = mount.file_name()?.to_str()?.strip_prefix(NAME)?;
    let (pid, again) = name.split_once(' ').unwrap_or((name, "1"));
    again.parse::<u32>().ok()?;
    pid.parse().ok()
}

/// Whether the tests of `package` spend their time flushing to disk, so gain from a RAM disk. The UI tests don't.
pub fn wanted(package: &str) -> bool {
    FLUSH_BOUND.contains(&package)
}

/// The mount points of our RAM disks whose process is gone.
fn abandoned(images: &[Image], alive: impl Fn(u32) -> bool) -> Vec<&str> {
    images.iter().filter_map(|i| i.mounts.iter().find(|m| owner(m).is_some_and(|pid| !alive(pid))).map(String::as_str)).collect()
}

/// Run `program` with `input`, and return what it prints.
fn output(program: &str, args: &[&str], input: &[u8]) -> Result<Vec<u8>, String> {
    let what = || format!("{program} {}", args.join(" "));
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{}: {e}", what()))?;
    if let Some(mut stdin) = child.stdin.take()
        && !input.is_empty()
    {
        stdin.write_all(input).map_err(|e| format!("{}: {e}", what()))?;
    }
    let out = child.wait_with_output().map_err(|e| format!("{}: {e}", what()))?;
    if !out.status.success() {
        return Err(format!("{}: {} {}", what(), out.status, String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(out.stdout)
}

fn images() -> Result<Vec<Image>, String> {
    let plist = output("/usr/bin/hdiutil", &["info", "-plist"], &[])?;
    let json = output("/usr/bin/plutil", &["-convert", "json", "-o", "-", "-"], &plist)?;
    parse_images(&String::from_utf8_lossy(&json))
}

/// Detach the RAM disk at `target`, a mount point (or, before there is one, a device), saying so when it can't.
fn detach(target: &str) {
    if let Err(e) = output("/usr/bin/hdiutil", &["detach", target, "-force"], &[]) {
        eprintln!("ram disk: {e}; if it is still attached, `hdiutil info` shows where");
    }
}

/// A RAM disk, detached when dropped.
pub struct RamDisk {
    device: String,
    mount: Option<String>,
    tmp: PathBuf,
}

impl RamDisk {
    /// The folder for `TMPDIR`.
    pub fn tmp(&self) -> &Path {
        &self.tmp
    }
}

impl Drop for RamDisk {
    fn drop(&mut self) {
        detach(self.mount.as_deref().unwrap_or(&self.device));
    }
}

/// Whether the process `pid` still runs. Only `ps` saying there is none counts: a `ps` that can't be run or is
/// killed says nothing, and the disk stays.
fn running(pid: u32) -> bool {
    let status = Command::new("/bin/ps").args(["-p", &pid.to_string()]).stdout(Stdio::null()).status();
    status.map_or(true, |s| s.code() != Some(1))
}

/// Detach the RAM disks that interrupted runs left behind.
fn sweep(alive: impl Fn(u32) -> bool) {
    match images() {
        Ok(images) => {
            for mount in abandoned(&images, alive) {
                eprintln!("ram disk: detaching {mount}, left by a run that was interrupted");
                detach(mount);
            }
        }
        Err(e) => eprintln!("ram disk: {e}"),
    }
}

fn create() -> Result<RamDisk, String> {
    let printed = output("/usr/bin/hdiutil", &["attach", "-nomount", &format!("ram://{SECTORS}")], &[])?;
    let printed = String::from_utf8_lossy(&printed);
    let device = device_of(&printed).ok_or_else(|| format!("hdiutil attach printed no device: {printed}"))?.to_owned();
    let report = images().map_err(|e| format!("{e}; could not verify {device}, so it is left attached. Check hdiutil info"))?;
    if !is_blank(&report, &device, SECTORS) {
        return Err(format!("{device} is not reported as the RAM disk just made, so it is left alone"));
    }
    // from here on, dropping it detaches it
    let mut disk = RamDisk { device, mount: None, tmp: PathBuf::new() };
    let name = format!("{NAME}{}", std::process::id());
    output("/usr/sbin/diskutil", &["erasevolume", "APFS", &name, &disk.device], &[])?;
    // where it really is: a name already taken is mounted under another one
    let mount = images()?
        .into_iter()
        .find(|i| i.devices.contains(&disk.device))
        .and_then(|i| i.mounts.into_iter().next())
        .ok_or_else(|| format!("{} was formatted but is not mounted", disk.device))?;
    let volume = PathBuf::from(&mount);
    disk.mount = Some(mount);
    // no Spotlight indexing of the tests' files; without the marker it only costs some speed
    let _ = std::fs::write(volume.join(".metadata_never_index"), "");
    disk.tmp = volume.join("tmp");
    std::fs::create_dir(&disk.tmp).map_err(|e| format!("{}: {e}", disk.tmp.display()))?;
    Ok(disk)
}

/// The RAM disk for this run's tests, when `wanted`; `None`, having said why, when they keep the usual temp folder.
/// Leftovers of earlier runs are detached either way.
pub fn for_tests(wanted: bool, available_mb: Option<u64>) -> Option<RamDisk> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    sweep(running);
    if !wanted {
        return None;
    }
    if std::env::var_os(SWITCH).is_some_and(|v| v == "0") {
        eprintln!("ram disk: off ({SWITCH}=0)");
        return None;
    }
    if let Some(mb) = available_mb.filter(|mb| *mb < MIN_AVAILABLE_MB) {
        eprintln!("ram disk: only {mb} MB of memory free, so test temp files stay in the usual folder");
        return None;
    }
    match create() {
        Ok(disk) => {
            eprintln!("test temp files are on a RAM disk: {} ({SWITCH}=0 to turn off)", disk.tmp.display());
            Some(disk)
        }
        Err(e) => {
            eprintln!("ram disk: {e}; test temp files stay in the usual folder");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As `hdiutil info -plist` reports them, converted: one image that isn't RAM, a blank RAM disk, one of ours
    /// formatted, and someone else's RAM disk.
    const INFO: &str = r#"{"images":[
        {"image-path":"/Users/x/a.dmg","system-entities":[{"dev-entry":"/dev/disk4"},{"dev-entry":"/dev/disk4s1","mount-point":"/Volumes/xtask-ram-7"}]},
        {"image-path":"ram://16777216","system-entities":[{"dev-entry":"/dev/disk21"}]},
        {"image-path":"ram://16777216","system-entities":[{"dev-entry":"/dev/disk23"},{"dev-entry":"/dev/disk24"},
            {"dev-entry":"/dev/disk24s1","mount-point":"/Volumes/xtask-ram-80507"}]},
        {"image-path":"ram://2048","system-entities":[{"dev-entry":"/dev/disk30","mount-point":"/Volumes/scratch"}]}
    ]}"#;

    #[test]
    fn only_the_packages_that_wait_on_the_drive_get_it() {
        assert!(wanted("lcc-engine") && wanted("lcc-catalog"));
        for other in ["lcc-ui-egui", "lcc-engine-extra", "lcc_engine", ""] {
            assert!(!wanted(other), "{other:?}");
        }
    }

    #[test]
    fn only_ram_images_are_read() {
        let images = parse_images(INFO).unwrap();
        assert_eq!(images.len(), 3);
        assert!(images.iter().all(|i| i.path.starts_with("ram://")));
        assert_eq!(images.get(1).map(|i| i.mounts.clone()), Some(vec!["/Volumes/xtask-ram-80507".to_owned()]));
        assert!(parse_images("{}").is_err());
        assert!(parse_images("Error: nope").is_err());
    }

    #[test]
    fn only_the_blank_ram_disk_of_the_size_asked_for_is_formatted() {
        let images = parse_images(INFO).unwrap();
        assert!(is_blank(&images, "/dev/disk21", 16_777_216));
        for (device, sectors, why) in [
            ("/dev/disk21", 16_777_215, "another size"),
            ("/dev/disk23", 16_777_216, "already formatted"),
            ("/dev/disk4", 16_777_216, "not RAM"),
            ("/dev/disk30", 2048, "mounted"),
            ("/dev/disk0", 16_777_216, "not reported"),
        ] {
            assert!(!is_blank(&images, device, sectors), "{why}");
        }
    }

    #[test]
    fn the_device_is_read_only_when_it_is_a_whole_disk() {
        assert_eq!(device_of("/dev/disk21          \t\n"), Some("/dev/disk21"));
        for bad in ["", "/dev/disk", "/dev/disk2s1", "/dev/rdisk2", "disk21", "hdiutil: attach failed"] {
            assert_eq!(device_of(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn only_our_disks_whose_process_is_gone_are_detached() {
        let images = parse_images(INFO).unwrap();
        assert_eq!(abandoned(&images, |_| false), ["/Volumes/xtask-ram-80507"]);
        assert!(abandoned(&images, |pid| pid == 80_507).is_empty());
        for other in ["/Volumes/xtask-ram-80507 x", "/Volumes/xtask-ram-", "/Volumes/scratch", "/tmp/xtask-ram-1"] {
            assert_eq!(owner(other), None, "{other}");
        }
        assert_eq!(owner("/Volumes/xtask-ram-80507"), Some(80_507));
        assert_eq!(owner("/Volumes/xtask-ram-80507 1"), Some(80_507));
    }

    /// Makes real disks: `cargo test -p xtask -- --ignored ram_disk` on a Mac.
    #[test]
    #[ignore = "attaches real disks"]
    fn a_real_ram_disk_is_made_detached_and_swept() {
        if !cfg!(target_os = "macos") {
            return;
        }
        let me = std::process::id();
        let disk = create().unwrap();
        let tmp = disk.tmp().to_owned();
        std::fs::write(tmp.join("a"), "a").unwrap();
        drop(disk);
        assert!(!tmp.exists());
        // one left behind, as after an interrupted run; only ours, whatever else is running
        let left = create().unwrap();
        let tmp = left.tmp().to_owned();
        std::mem::forget(left);
        sweep(running);
        assert!(tmp.is_dir(), "a running process keeps its disk");
        sweep(|pid| pid != me);
        assert!(!tmp.exists());
        assert!(images().unwrap().iter().all(|i| i.mounts.iter().all(|m| owner(m) != Some(me))));
    }

    #[test]
    fn a_process_counts_as_gone_only_when_ps_says_so() {
        assert!(running(std::process::id()));
        if cfg!(target_os = "macos") {
            assert!(!running(99_999_999));
        }
    }
}
