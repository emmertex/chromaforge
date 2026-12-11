use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::download::Downloaded;
use crate::error::UpdateError;
use crate::target::Kind;

#[cfg(unix)]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
pub mod zipswap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Restart {
    QuitAndRelaunch,
    QuitOnly,
    Manual,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    pub summary: String,
    pub steps: Vec<String>,
    pub destination: Option<PathBuf>,
    pub restart: Restart,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    pub message: String,
    pub exit: bool,
}

impl Outcome {
    pub fn manual(file: &Path) -> Outcome {
        Outcome {
            message: format!("The update was downloaded to {}. Quit the app and unpack it over this installation.", file.display()),
            exit: false,
        }
    }
}

pub fn plan(kind: Kind, file: &Path, version: &str, copy: &CopyKind) -> Plan {
    match kind {
        Kind::Msi => Plan {
            summary: format!("Run the {version} installer"),
            steps: vec![
                "The app quits so the installer can replace its files.".into(),
                "The installer runs and Windows asks for permission when it needs it.".into(),
                "The app starts again when the installer is done.".into(),
            ],
            destination: None,
            restart: Restart::QuitAndRelaunch,
        },
        Kind::Dmg => Plan {
            summary: format!("Install {version} from the disk image"),
            steps: vec![
                "The disk image is opened and its app copied next to this one, then checked.".into(),
                "The new app takes this one's place (this one is put back if anything fails).".into(),
                "The new version starts as soon as this one quits.".into(),
            ],
            destination: install_dir(),
            restart: Restart::QuitAndRelaunch,
        },
        Kind::AppImage => Plan {
            summary: format!("Replace this program with {version}"),
            steps: vec![
                "Once this program has quit, the new version takes its place (the old one is kept as .old).".into(),
                "The new version starts as soon as this one has quit.".into(),
            ],
            destination: current_exe(),
            restart: Restart::QuitAndRelaunch,
        },
        Kind::Archive if let Some((dir, _)) = copy.swaps() => Plan {
            summary: format!("Update this copy to {version}"),
            steps: vec![
                "The new version is unpacked beside this one and checked, and replaces this copy's files.".into(),
                "When the app quits, the new version starts. Your settings, and portable.txt with the portable data, stay as they are.".into(),
                "The previous files are kept until the new version is up; if it can't start, they are put back.".into(),
            ],
            destination: Some(dir.to_path_buf()),
            restart: Restart::QuitAndRelaunch,
        },
        Kind::Archive => Plan {
            summary: format!("Download {version} and install it by hand"),
            steps: vec![
                format!("The file is saved beside this download ({}) and its folder is shown.", file.display()),
                "Quit the app and unpack it over this installation.".into(),
            ],
            destination: Some(file.to_path_buf()),
            restart: Restart::Manual,
        },
        Kind::Checksums => Plan {
            summary: "Nothing to install: this is the release's checksum list".into(),
            steps: vec!["Pick the file for this system instead.".into()],
            destination: None,
            restart: Restart::Manual,
        },
    }
}

pub fn install(kind: Kind, downloaded: &Downloaded, version: &str) -> Result<Outcome, UpdateError> {
    install_with(kind, downloaded, version, &copy_kind(), &mut |f: &Path| reveal(f).map_err(|e| e.to_string()))
}

pub fn install_with(
    kind: Kind,
    downloaded: &Downloaded,
    version: &str,
    copy: &CopyKind,
    show: &mut dyn FnMut(&Path) -> Result<(), String>,
) -> Result<Outcome, UpdateError> {
    match kind {
        Kind::Msi => install_msi(&downloaded.path),
        Kind::Dmg => install_dmg(&downloaded.path, version),
        Kind::AppImage => install_appimage(&downloaded.path),
        Kind::Archive => match copy.swaps() {
            Some((dir, exe_name)) => install_zip(&downloaded.path, dir, exe_name, version),
            None => show(&downloaded.path).map_err(UpdateError::Install).map(|()| Outcome::manual(&downloaded.path)),
        },
        Kind::Checksums => Err(UpdateError::Install("that file is the release's checksum list, not an update".into())),
    }
    .map_err(|e| match e {
        UpdateError::Install(_) => e,
        other => UpdateError::Install(other.to_string()),
    })
    .map(|mut out| {
        if out.message.is_empty() {
            out.message = format!("Installing {version} has started.");
        }
        out
    })
}

fn app_bundle() -> Option<PathBuf> {
    let exe = current_exe()?;
    app_bundle_of(&exe, command_line_tool(&exe))
}

fn app_bundle_of(exe: &Path, cli: bool) -> Option<PathBuf> {
    if cli {
        return None;
    }
    bundle_of(exe)
}

static COMMAND_LINE_TOOL: AtomicBool = AtomicBool::new(false);

pub fn mark_command_line_tool() {
    COMMAND_LINE_TOOL.store(true, Ordering::Relaxed);
}

pub fn is_command_line_tool() -> bool {
    COMMAND_LINE_TOOL.load(Ordering::Relaxed)
}

fn command_line_tool(exe: &Path) -> bool {
    is_command_line_tool() || is_cli(exe)
}

fn is_cli(exe: &Path) -> bool {
    exe.file_stem().is_some_and(|name| name.eq_ignore_ascii_case(lcc_brand::CLI_BINARY))
}

#[cfg(any(target_os = "macos", test))]
fn cli_in_bundle(exe: &Path, cli: bool) -> Option<UpdateError> {
    let bundle = bundle_of(exe).filter(|_| cli)?;
    Some(UpdateError::Install(format!(
        "{} is part of {} and doesn't install updates itself: open {} and install the update there, which updates {} too",
        lcc_brand::CLI_BINARY,
        bundle.display(),
        lcc_brand::DISPLAY_NAME,
        lcc_brand::CLI_BINARY
    )))
}

fn bundle_of(exe: &Path) -> Option<PathBuf> {
    exe.ancestors().find(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("app"))).map(Path::to_path_buf)
}

fn install_dir() -> Option<PathBuf> {
    app_bundle()?.parent().map(Path::to_path_buf)
}

fn current_exe() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    Some(std::fs::canonicalize(&exe).unwrap_or(exe))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CopyKind {
    Msi,
    Zip { dir: PathBuf, exe_name: String, swappable: bool },
    Other,
}

impl CopyKind {
    fn swaps(&self) -> Option<(&Path, &str)> {
        match self {
            CopyKind::Zip { dir, exe_name, swappable: true } => Some((dir, exe_name)),
            _ => None,
        }
    }

    pub fn swappable(&self) -> bool {
        self.swaps().is_some()
    }
}

pub fn copy_kind() -> CopyKind {
    if !cfg!(windows) {
        return CopyKind::Other;
    }
    let Ok(exe) = std::env::current_exe() else { return CopyKind::Other };
    let (Some(dir), Some(name)) = (exe.parent(), exe.file_name().map(|n| n.to_string_lossy().to_string())) else { return CopyKind::Other };
    if !updates_itself(&name, is_command_line_tool()) {
        return CopyKind::Other;
    }
    match crate::msi::installed_by_msi(&exe) {
        Ok(true) => CopyKind::Msi,
        Ok(false) => {
            let swappable = !under_program_files(dir) && zipswap::writable(dir, &name);
            CopyKind::Zip { dir: dir.to_path_buf(), exe_name: name, swappable }
        }
        Err(e) => {
            log::warn!("updates: could not tell whether the installer put {} there ({e}); it is updated by hand", exe.display());
            CopyKind::Other
        }
    }
}

fn under_program_files(dir: &Path) -> bool {
    let roots: Vec<PathBuf> = ["ProgramFiles", "ProgramW6432", "ProgramFiles(x86)"]
        .iter()
        .filter_map(std::env::var_os)
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .collect();
    inside_any(dir, &roots)
}

fn inside_any(dir: &Path, roots: &[PathBuf]) -> bool {
    let canonical = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()).to_string_lossy().to_lowercase();
    let dir = canonical(dir);
    roots.iter().map(|r| canonical(r)).any(|root| {
        let root = root.trim_end_matches(['\\', '/']);
        dir == root || dir.strip_prefix(root).is_some_and(|rest| rest.starts_with(['\\', '/']))
    })
}

static PIPE_TO_NEW_VERSION: std::sync::Mutex<Option<std::process::ChildStdin>> = std::sync::Mutex::new(None);

fn install_zip(zip: &Path, dir: &Path, exe_name: &str, version: &str) -> Result<Outcome, UpdateError> {
    let current = crate::Version::current().to_text();
    let files = zipswap::swap_in(zip, dir, exe_name, &current, version, &mut |exe| {
        let mut child = without_start_variables(&mut Command::new(exe))
            .env(lcc_brand::env_var(zipswap::AFTER_UPDATE), "1")
            .stdin(std::process::Stdio::piped())
            .current_dir(dir)
            .spawn()
            .map_err(|e| e.to_string())?;
        *PIPE_TO_NEW_VERSION.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = child.stdin.take();
        Ok(())
    })?;
    log::info!("updates: {files} files of {} replaced by {version}", dir.display());
    Ok(Outcome { message: format!("{version} is in place. The app restarts when it quits."), exit: true })
}

pub use zipswap::Start;

pub fn on_start() -> Start {
    let Some(exe) = zip_copy_exe() else { return Start::Go };
    let after_update = lcc_brand::env_is_set(zipswap::AFTER_UPDATE);
    let on_start = if lcc_brand::env_is_set(zipswap::WINDOW_RETRY) { zipswap::on_start_again } else { zipswap::on_start };
    on_start(
        &exe,
        after_update,
        &mut || {
            let _ = std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink());
        },
        &mut |previous| {
            without_start_variables(&mut Command::new(previous))
                .current_dir(previous.parent().unwrap_or(Path::new(".")))
                .spawn()
                .map(|_| ())
                .map_err(|e| e.to_string())
        },
    )
}

fn without_start_variables(c: &mut Command) -> &mut Command {
    for name in [zipswap::AFTER_UPDATE, zipswap::WINDOW_RETRY] {
        for prefix in std::iter::once(lcc_brand::ENV_PREFIX).chain(lcc_brand::LEGACY_ENV_PREFIXES.iter().copied()) {
            c.env_remove(format!("{prefix}_{name}"));
        }
    }
    c
}

pub fn confirm_update() {
    if let Some(exe) = zip_copy_exe() {
        zipswap::confirm(&exe);
    }
}

pub fn release_start() {
    if let Some(exe) = zip_copy_exe() {
        zipswap::release_start(&exe);
    }
}

fn zip_copy_exe() -> Option<PathBuf> {
    if !cfg!(windows) {
        return None;
    }
    let exe = std::env::current_exe().ok()?;
    updates_itself(&exe.file_name()?.to_string_lossy(), is_command_line_tool()).then_some(exe)
}

fn updates_itself(exe_name: &str, cli: bool) -> bool {
    !cli && exe_name.eq_ignore_ascii_case(&format!("{}.exe", lcc_brand::BINARY))
}

#[cfg(any(windows, test))]
fn ps_single_quoted(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

#[cfg(any(windows, test))]
fn msi_update_script(pid: u32, msi: &str, log: &str, note: &str, relaunch: Option<&str>) -> String {
    let args = ps_single_quoted(&format!("/i \"{msi}\" /passive /norestart /l*v \"{log}\""));
    let start = relaunch.map_or(String::new(), |exe| format!(" if ($c -eq 0) {{ Start-Process -FilePath {} }}", ps_single_quoted(exe)));
    let failed = format!(
        "('The installer stopped with code ' + $c + ' (1602: the permission prompt was declined); its log is ' + {}) | Out-File -FilePath {} -Encoding utf8",
        ps_single_quoted(log),
        ps_single_quoted(note)
    );
    format!(
        "Wait-Process -Id {pid} -ErrorAction SilentlyContinue; $c = $null; $c = (Start-Process -FilePath 'msiexec.exe' -ArgumentList {args} -Wait -PassThru).ExitCode;{start} if (($c -ne 0) -and ($c -ne 3010)) {{ {failed} }}"
    )
}

#[cfg(windows)]
const MSI_LOG: &str = "update-install.log";

#[cfg(windows)]
const HELPER_START: std::time::Duration = std::time::Duration::from_millis(1500);

#[cfg(windows)]
fn install_msi(msi: &Path) -> Result<Outcome, UpdateError> {
    use std::os::windows::process::CommandExt;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    let stage = msi.parent().unwrap_or(Path::new("."));
    let relaunch = std::env::current_exe().map(|exe| exe.to_string_lossy().to_string()).ok();
    let script = msi_update_script(
        std::process::id(),
        &msi.to_string_lossy(),
        &stage.join(MSI_LOG).to_string_lossy(),
        &stage.join(FAILURE_NOTE).to_string_lossy(),
        relaunch.as_deref(),
    );
    let helper = |flags: u32| {
        Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-Command", &script])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .creation_flags(flags)
            .spawn()
    };
    let mut child = helper(CREATE_NO_WINDOW | CREATE_BREAKAWAY_FROM_JOB)
        .or_else(|_| helper(CREATE_NO_WINDOW))
        .map_err(|e| UpdateError::Install(format!("could not start the installer ({}): {e}", msi.display())))?;
    let started = std::time::Instant::now();
    while started.elapsed() < HELPER_START {
        match child.try_wait() {
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(100)),
            Ok(Some(status)) => {
                return Err(UpdateError::Install(format!(
                    "the helper that runs the installer ended before the app quit ({status}), so nothing was installed: run {} yourself",
                    msi.display()
                )));
            }
            Err(e) => {
                log::warn!("updates: could not tell whether the installer's helper is running: {e}");
                break;
            }
        }
    }
    log::info!("updates: the installer's helper (process {}) runs {} once the app has quit", child.id(), msi.display());
    Ok(Outcome {
        message: format!("The installer starts once the app has quit (process {}). The app starts again when the installer is done.", child.id()),
        exit: true,
    })
}

#[cfg(not(windows))]
fn install_msi(msi: &Path) -> Result<Outcome, UpdateError> {
    Err(UpdateError::Install(format!("{} is a Windows installer; this system runs it another way", msi.display())))
}

#[cfg(target_os = "macos")]
fn install_dmg(dmg: &Path, version: &str) -> Result<Outcome, UpdateError> {
    macos::install_dmg(dmg, version)
}

#[cfg(not(target_os = "macos"))]
fn install_dmg(dmg: &Path, _version: &str) -> Result<Outcome, UpdateError> {
    Err(UpdateError::Install(format!("{} is a macOS disk image; this system runs it another way", dmg.display())))
}

#[cfg(all(unix, not(target_os = "macos")))]
fn install_appimage(new: &Path) -> Result<Outcome, UpdateError> {
    use std::os::unix::fs::PermissionsExt;

    if !new.is_file() {
        return Err(UpdateError::Install(format!("{} is not there", new.display())));
    }
    let running = this_appimage().ok_or_else(|| {
        UpdateError::Install(format!(
            "this copy of the app is not running from an AppImage; the update was downloaded to {}, install it the way this copy was installed",
            new.display()
        ))
    })?;
    let stage = new.parent().unwrap_or_else(|| Path::new("."));
    let staged = running.with_file_name(format!("{}.new-{}", file_name(&running), std::process::id()));
    std::fs::copy(new, &staged).map_err(|e| UpdateError::Install(format!("could not place the new version next to {}: {e}", running.display())))?;
    if let Err(e) = std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755)) {
        let _ = std::fs::remove_file(&staged);
        return Err(UpdateError::Install(format!("could not make {} runnable: {e}", staged.display())));
    }
    let old = running.with_file_name(format!("{}.old", file_name(&running)));
    let note = stage.join(FAILURE_NOTE);
    let base = linux::script_base(std::env::var_os("XDG_RUNTIME_DIR"), stage);
    linux::start(
        &base,
        |folder| {
            linux::swap_script(&linux::Swap {
                running: &running,
                staged: &staged,
                old: &old,
                note: &note,
                folder,
                pid: std::process::id(),
                wait: linux::WAIT_FOR_EXIT,
            })
        },
        &staged,
    )?;
    Ok(Outcome {
        message: format!(
            "The new version replaces {} and starts once the app has quit. The previous file is kept as {} until then.",
            running.display(),
            old.display()
        ),
        exit: true,
    })
}

#[cfg(not(all(unix, not(target_os = "macos"))))]
fn install_appimage(new: &Path) -> Result<Outcome, UpdateError> {
    Err(UpdateError::Install(format!("{} is an AppImage; this system installs it another way", new.display())))
}

pub fn runs_from_appimage() -> bool {
    this_appimage().is_some()
}

fn this_appimage() -> Option<PathBuf> {
    appimage_path(std::env::var_os("APPIMAGE"), std::env::var_os("APPDIR"), current_exe())
}

fn appimage_path(appimage: Option<std::ffi::OsString>, appdir: Option<std::ffi::OsString>, exe: Option<PathBuf>) -> Option<PathBuf> {
    let path = PathBuf::from(appimage?);
    if !path.is_absolute() || !path.is_file() {
        return None;
    }
    let mount = PathBuf::from(appdir?);
    let exe = exe.filter(|e| e.is_absolute())?;
    if !mount.is_absolute() {
        return None;
    }
    let (mount, exe) = (std::fs::canonicalize(&mount).ok()?, std::fs::canonicalize(&exe).ok()?);
    if !exe.starts_with(&mount) {
        return None;
    }
    Some(std::fs::canonicalize(&path).unwrap_or(path))
}

#[cfg(all(unix, not(target_os = "macos")))]
fn file_name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| lcc_brand::BINARY.to_string())
}

pub fn clean_up_after_update(stage: &Path) {
    if let Some(exe) = zip_copy_exe()
        && let (Some(dir), Some(name)) = (exe.parent(), exe.file_name())
    {
        zipswap::clean_up(dir, &name.to_string_lossy());
    }
    if let Some(note) = take_failure_note(stage) {
        log::warn!("updates: the last update was not installed: {note}");
    }
    #[cfg(target_os = "macos")]
    match macos::remove_previous(app_bundle().as_deref()) {
        Ok(Some(old)) => log::info!("updates: deleted the previous version, {}", old.display()),
        Ok(None) => {}
        Err(e) => log::warn!("updates: could not delete the previous version beside the app: {e}"),
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    match linux::remove_previous(this_appimage().map(PathBuf::into_os_string)) {
        Ok(Some(old)) => log::info!("updates: deleted the previous version, {}", old.display()),
        Ok(None) => {}
        Err(e) => log::warn!("updates: could not delete the previous version beside $APPIMAGE: {e}"),
    }
}

pub(crate) const FAILURE_NOTE: &str = "update-failed.txt";

const MAX_NOTE_BYTES: u64 = 4096;

pub(crate) fn take_failure_note(stage: &Path) -> Option<String> {
    use std::io::Read;
    let path = stage.join(FAILURE_NOTE);
    let meta = std::fs::symlink_metadata(&path).ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    let mut text = String::new();
    let read = std::fs::File::open(&path).and_then(|f| f.take(MAX_NOTE_BYTES).read_to_string(&mut text));
    if let Err(e) = std::fs::remove_file(&path) {
        log::warn!("updates: could not delete {}: {e}", path.display());
    }
    match read {
        Ok(_) => Some(text.trim_start_matches('\u{feff}').trim().to_string()).filter(|t| !t.is_empty()),
        Err(e) => Some(format!("{} could not be read: {e}", path.display())),
    }
}

pub fn reveal(file: &Path) -> Result<(), UpdateError> {
    if !file.is_file() {
        return Err(UpdateError::Install(format!("{} is not there any more", file.display())));
    }
    let dir = file.parent().unwrap_or(file);
    let mut cmd = if cfg!(windows) {
        let mut c = Command::new("explorer");
        c.arg(format!("/select,{}", file.display()));
        c
    } else if cfg!(target_os = "macos") {
        let mut c = Command::new("/usr/bin/open");
        c.arg("-R").arg(file);
        c
    } else {
        let mut c = Command::new("xdg-open");
        c.arg(dir);
        c
    };
    cmd.spawn().map(|_| ()).map_err(|e| UpdateError::Install(format!("could not show {}: {e}", dir.display())))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn downloaded(name: &str) -> Downloaded {
        Downloaded { path: PathBuf::from("/tmp").join(name), bytes: 1, sha256: String::new(), name: name.into() }
    }

    #[test]
    fn plans_say_what_happens() {
        let other = CopyKind::Other;
        let p = plan(Kind::Msi, Path::new("/tmp/a.msi"), "1.2.3", &other);
        assert!(p.summary.contains("1.2.3") && p.summary.contains("installer"));
        let steps = p.steps.join(" ");
        assert!(steps.contains("quits so the installer"), "{steps}");
        assert!(steps.contains("installer runs"), "{steps}");
        assert!(steps.contains("starts again when the installer is done"), "{steps}");
        assert_eq!(p.restart, Restart::QuitAndRelaunch);
        let a = plan(Kind::Archive, Path::new("/tmp/a.zip"), "1.2.3", &other);
        assert_eq!(a.restart, Restart::Manual);
        assert!(a.destination.is_some());
        let c = plan(Kind::Checksums, Path::new("/tmp/SHA256SUMS.txt"), "1.2.3", &other);
        assert!(c.summary.contains("Nothing to install"));
    }

    #[test]
    fn a_started_version_does_not_inherit_how_this_one_started() {
        let mut c = Command::new("x");
        without_start_variables(&mut c);
        let removed: Vec<String> = c.get_envs().filter(|(_, v)| v.is_none()).map(|(k, _)| k.to_string_lossy().to_string()).collect();
        for prefix in std::iter::once(lcc_brand::ENV_PREFIX).chain(lcc_brand::LEGACY_ENV_PREFIXES.iter().copied()) {
            for name in [zipswap::AFTER_UPDATE, zipswap::WINDOW_RETRY] {
                assert!(removed.iter().any(|k| k.eq_ignore_ascii_case(&format!("{prefix}_{name}"))), "{prefix}_{name}");
            }
        }
    }

    #[test]
    fn the_msi_helper_waits_installs_and_relaunches() {
        let script =
            msi_update_script(1234, r"C:\Updates\app 1.2.3.msi", r"C:\Updates\i.log", r"C:\Updates\n.txt", Some(r"C:\Program Files\app\app.exe"));
        assert!(script.starts_with("Wait-Process -Id 1234 -ErrorAction SilentlyContinue; "), "{script}");
        assert!(
            script.contains(r#"(Start-Process -FilePath 'msiexec.exe' -ArgumentList '/i "C:\Updates\app 1.2.3.msi" /passive /norestart /l*v "C:\Updates\i.log"' -Wait -PassThru).ExitCode"#),
            "{script}"
        );
        assert!(script.contains(r"if ($c -eq 0) { Start-Process -FilePath 'C:\Program Files\app\app.exe' }"), "{script}");
        assert!(script.contains("if (($c -ne 0) -and ($c -ne 3010)) {"), "{script}");
        assert!(script.contains(r"Out-File -FilePath 'C:\Updates\n.txt'"), "{script}");
        let bare = msi_update_script(7, r"C:\x.msi", r"C:\l.log", r"C:\n.txt", None);
        assert!(bare.contains("'msiexec.exe'") && !bare.contains("($c -eq 0)"), "{bare}");
    }

    #[test]
    fn the_msi_helper_quotes_paths_the_way_powershell_reads_them() {
        assert_eq!(ps_single_quoted(r"C:\plain\path.msi"), r"'C:\plain\path.msi'");
        assert_eq!(ps_single_quoted("it's O'Brien's.msi"), r"'it''s O''Brien''s.msi'");
        let script = msi_update_script(
            1,
            r"C:\Users\O'Brien\app 1.2.3.msi",
            r"C:\Users\O'Brien\i.log",
            r"C:\Users\O'Brien\$n.txt",
            Some(r"C:\it's me\app.exe"),
        );
        assert!(script.contains(r#""C:\Users\O''Brien\app 1.2.3.msi""#), "{script}");
        assert!(script.contains(r"'C:\it''s me\app.exe'"), "{script}");
        assert!(script.contains(r"'C:\Users\O''Brien\$n.txt'"), "{script}");
    }

    #[cfg(windows)]
    #[test]
    fn the_msi_helper_runs_and_reports_a_failed_install() {
        use std::os::windows::process::CommandExt;
        let dir = lcc_testkit::TempDir::new("lcc-msi-helper");
        let note = dir.join(FAILURE_NOTE);
        let missing = dir.join("it's missing.msi");
        let script = msi_update_script(0x7FFF_FFFC, &missing.to_string_lossy(), &dir.join(MSI_LOG).to_string_lossy(), &note.to_string_lossy(), None)
            .replace("/passive", "/quiet");
        let status = Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-Command", &script])
            .creation_flags(0x0800_0000)
            .status()
            .expect("Windows PowerShell runs");
        assert!(status.success(), "{status}");
        let text = take_failure_note(&dir).expect("the failed install leaves a note");
        assert!(text.starts_with("The installer stopped with code 1619") && text.contains(MSI_LOG), "{text}");
        assert_eq!(take_failure_note(&dir), None, "the note is deleted once read");
    }

    #[test]
    fn a_zip_copy_swaps_only_when_it_can() {
        let copy = |swappable| CopyKind::Zip { dir: PathBuf::from("/tmp/copy"), exe_name: "app.exe".into(), swappable };
        let swaps = plan(Kind::Archive, Path::new("/tmp/a.zip"), "1.2.3", &copy(true));
        assert_eq!((swaps.restart, swaps.destination), (Restart::QuitAndRelaunch, Some(PathBuf::from("/tmp/copy"))));
        assert_eq!(plan(Kind::Archive, Path::new("/tmp/a.zip"), "1.2.3", &copy(false)).restart, Restart::Manual);
        assert_eq!(plan(Kind::Archive, Path::new("/tmp/a.zip"), "1.2.3", &CopyKind::Msi).restart, Restart::Manual);
        assert!(copy(true).swappable() && !copy(false).swappable() && !CopyKind::Msi.swappable());
    }

    #[test]
    fn program_files_is_recognised_whatever_the_case() {
        let root = std::env::temp_dir().join(format!("lcc-pf-{}", std::process::id()));
        let inside = root.join("Some App");
        std::fs::create_dir_all(&inside).unwrap();
        let roots = [root.clone()];
        assert!(inside_any(&inside, &roots));
        assert!(inside_any(&root, &roots));
        assert!(inside_any(&PathBuf::from(inside.to_string_lossy().to_uppercase()), &roots) || !cfg!(windows));
        let sibling = PathBuf::from(format!("{} (x86)", root.display()));
        std::fs::create_dir_all(&sibling).unwrap();
        assert!(!inside_any(&sibling, &roots));
        assert!(!inside_any(&std::env::temp_dir(), &roots));
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&sibling);
    }

    #[test]
    fn a_development_build_is_neither_an_msi_nor_a_zip_copy() {
        assert_eq!(copy_kind(), CopyKind::Other);
        assert_eq!(on_start(), Start::Go);
    }

    #[test]
    fn a_disk_image_plan_names_no_folder_when_this_program_is_not_in_an_app_bundle() {
        assert_eq!(app_bundle(), None);
        let p = plan(Kind::Dmg, Path::new("/tmp/a.dmg"), "1.2.3", &CopyKind::Other);
        assert_eq!(p.destination, None, "a program outside a bundle must not plan an install into {:?}", p.destination);
    }

    #[test]
    fn the_cli_inside_the_bundle_never_installs_the_app() {
        let app = Path::new("/Applications/X.app/Contents/MacOS/X");
        let cli = PathBuf::from(format!("/Applications/X.app/Contents/MacOS/{}", lcc_brand::CLI_BINARY));
        assert_eq!(app_bundle_of(app, is_cli(app)), Some(PathBuf::from("/Applications/X.app")));
        assert_eq!(app_bundle_of(&cli, is_cli(&cli)), None, "the CLI is not the bundle's app");
        assert!(cli_in_bundle(app, is_cli(app)).is_none(), "the app installs its own updates");
        let err = cli_in_bundle(&cli, is_cli(&cli)).expect("the CLI in the bundle is refused");
        assert!(err.to_string().contains(lcc_brand::DISPLAY_NAME) && err.to_string().contains("install the update there"), "{err}");
        let outside = PathBuf::from(format!("/usr/local/bin/{}", lcc_brand::CLI_BINARY));
        assert!(cli_in_bundle(&outside, is_cli(&outside)).is_none());
    }

    #[test]
    fn the_app_executable_marked_as_the_cli_never_installs_the_app() {
        let app = Path::new("/Applications/X.app/Contents/MacOS/X");
        mark_command_line_tool();
        assert!(is_command_line_tool());
        assert_eq!(app_bundle_of(app, command_line_tool(app)), None, "the CLI is not the bundle's app, whatever executable it runs");
        let err = cli_in_bundle(app, command_line_tool(app)).expect("the CLI in the bundle is refused");
        assert!(err.to_string().contains("install the update there"), "{err}");
    }

    #[test]
    fn the_app_executable_updates_its_windows_copy_only_as_the_app() {
        let app = format!("{}.exe", lcc_brand::BINARY);
        assert!(updates_itself(&app, false), "the app updates its copy");
        assert!(updates_itself(&app.to_uppercase(), false), "case aside");
        assert!(!updates_itself(&app, true), "the CLI leaves the copy to the app");
        assert!(!updates_itself(&format!("{}.exe", lcc_brand::CLI_BINARY), false), "nor any other program");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn installing_a_disk_image_from_outside_an_app_bundle_points_to_the_release_page() {
        let err = install(Kind::Dmg, &downloaded("nowhere/a.dmg"), "1.2.3").expect_err("refused");
        assert!(matches!(err, UpdateError::Install(_)), "{err}");
        assert!(err.to_string().contains("/releases/tag/v1.2.3"), "the error should point to the release page: {err}");
    }

    #[test]
    fn installs_that_cannot_work_are_refused() {
        {
            let err = install(Kind::Checksums, &downloaded("SHA256SUMS.txt"), "1.2.3").expect_err("refused");
            assert!(matches!(err, UpdateError::Install(_)), "{err}");
            assert!(err.to_string().contains("checksum"));
        }
        {
            let err = install(Kind::Archive, &downloaded("nowhere/a.zip"), "1.2.3").expect_err("refused");
            assert!(matches!(err, UpdateError::Install(_)), "{err}");
        }
        {
            if cfg!(all(unix, not(target_os = "macos"))) {
                let err = install(Kind::AppImage, &downloaded("nowhere.AppImage"), "1.2.3").expect_err("refused");
                assert!(err.to_string().contains("not there"), "{err}");
            }
        }
        {
            if cfg!(windows) {
                return;
            }
            let err = install(Kind::Msi, &downloaded("a.msi"), "1.2.3").expect_err("refused");
            assert!(err.to_string().contains("Windows installer"), "{err}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn only_a_real_appimage_file_is_replaced() {
        let exe = current_exe().expect("test exe");
        let mount = || exe.parent().map(|d| d.as_os_str().to_os_string());
        assert_eq!(appimage_path(None, mount(), Some(exe.clone())), None, "not started from an AppImage");
        assert_eq!(appimage_path(Some("/nowhere/app.AppImage".into()), mount(), Some(exe.clone())), None);
        assert!(appimage_path(Some(exe.clone().into_os_string()), mount(), Some(exe.clone())).is_some());
    }

    #[cfg(unix)]
    #[test]
    fn an_appimage_inherited_from_another_app_is_not_this_copys() {
        let root = lcc_testkit::TempDir::new("lcc-updater-appimage");
        let other = root.join("Other.AppImage");
        std::fs::write(&other, "another app").unwrap();
        let mount = root.join(".mount_Other");
        std::fs::create_dir_all(mount.join("usr/bin")).unwrap();
        let inside = mount.join("usr/bin/other");
        std::fs::write(&inside, "").unwrap();
        let tarball = root.join("tarball/bin/app");
        std::fs::create_dir_all(tarball.parent().unwrap()).unwrap();
        std::fs::write(&tarball, "").unwrap();
        let var = |p: &Path| Some(p.as_os_str().to_os_string());
        let canon = std::fs::canonicalize(&other).unwrap();
        assert_eq!(appimage_path(var(&other), var(&mount), Some(inside.clone())), Some(canon));
        assert_eq!(appimage_path(var(&other), var(&mount), Some(tarball.clone())), None);
        assert_eq!(appimage_path(var(&other), None, Some(inside.clone())), None);
        assert_eq!(appimage_path(var(&other), Some("".into()), Some(inside.clone())), None);
        assert_eq!(appimage_path(var(&other), Some(".mount_Other".into()), Some(inside.clone())), None);
        assert_eq!(appimage_path(var(&other), var(&mount), None), None);
        assert_eq!(appimage_path(Some("Other.AppImage".into()), var(&mount), Some(inside.clone())), None, "a relative file");
        let lookalike = root.join(".mount_Other2/usr/bin/x");
        std::fs::create_dir_all(lookalike.parent().unwrap()).unwrap();
        std::fs::write(&lookalike, "").unwrap();
        assert_eq!(appimage_path(var(&other), var(&mount), Some(lookalike)), None);
    }
}
