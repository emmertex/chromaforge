//! Sources: own design, after the in-process DMG install of craft-launcher
//! (storytold/craft-launcher, Apache-2.0; no code copied) and the documented options of

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};

use super::Outcome;
use crate::error::UpdateError;
use crate::version::Version;

const HDIUTIL: &str = "/usr/bin/hdiutil";
const DITTO: &str = "/usr/bin/ditto";
const PLUTIL: &str = "/usr/bin/plutil";
const SW_VERS: &str = "/usr/bin/sw_vers";
const SH: &str = "/bin/sh";
const MAX_PLIST: u64 = 1 << 20;
const RELAUNCH: &str =
    "i=0; while kill -0 \"$1\" 2>/dev/null; do [ \"$i\" -ge 6000 ] && exit 0; /bin/sleep 0.1; i=$((i+1)); done; exec /usr/bin/open -n \"$2\"";

pub(super) fn install_dmg(dmg: &Path, version: &str) -> Result<Outcome, UpdateError> {
    if let Some(refused) = super::current_exe().and_then(|exe| super::cli_in_bundle(&exe, super::command_line_tool(&exe))) {
        return Err(refused);
    }
    install_dmg_at(dmg, super::app_bundle().as_deref(), version, &mut relaunch)
}

pub(super) fn install_dmg_at(
    dmg: &Path,
    bundle: Option<&Path>,
    version: &str,
    launch: &mut dyn FnMut(&Path) -> Result<(), String>,
) -> Result<Outcome, UpdateError> {
    let Some(bundle) = bundle else {
        return Err(UpdateError::Install(format!(
            "this copy of the app is not running from {}.app, so there is no installed app here to replace; download {} from {} and install it from there",
            lcc_brand::DISPLAY_NAME,
            plain(version),
            release_page(version)
        )));
    };
    let (Some(dir), Some(name)) = (bundle.parent(), bundle.file_name()) else {
        return Err(UpdateError::Install(format!("could not tell which folder {} is in", bundle.display())));
    };
    let name = name.to_string_lossy();
    let staged = dir.join(format!(".{name}.partial"));
    let old = dir.join(format!(".{name}.old"));
    if bundle.components().any(|c| c.as_os_str() == "AppTranslocation") {
        return Err(move_first(bundle));
    }
    if !bundle.is_dir() {
        let hint = if old.is_dir() { format!("; the previous version may be at {}: rename it back to use it", old.display()) } else { String::new() };
        return Err(UpdateError::Install(format!("{} is not an app bundle this update can replace{hint}", bundle.display())));
    }
    if !dmg.is_file() {
        return Err(UpdateError::Install(format!("the disk image {} is not there any more; download the update again", dmg.display())));
    }
    clear(&staged)?;
    clear(&old)?;

    {
        let mount = Mount::attach(dmg)?;
        let source = mount.app()?;
        copy(&source, &staged)?;
    }
    if let Err(e) = check_version(&staged, version) {
        remove_quietly(&staged);
        return Err(e);
    }
    swap(bundle, &staged, &old)?;

    match launch(bundle) {
        Ok(()) => Ok(Outcome {
            message: format!("{} was installed as {}. It starts again as soon as this one quits.", plain(version), bundle.display()),
            exit: true,
        }),
        Err(e) => Ok(Outcome {
            message: format!(
                "{} was installed as {}, but it could not be started again ({e}). Quit the app and start it yourself.",
                plain(version),
                bundle.display()
            ),
            exit: true,
        }),
    }
}

fn plain(version: &str) -> &str {
    let v = version.trim();
    v.strip_prefix(['v', 'V']).unwrap_or(v)
}

fn release_page(version: &str) -> String {
    let repo = lcc_brand::REPOSITORY.trim().trim_end_matches('/').trim_end_matches(".git");
    let repo = if repo.contains("://") { repo.to_string() } else { format!("https://github.com/{repo}") };
    format!("{repo}/releases/tag/v{}", plain(version))
}

fn short_version(version: &str) -> &str {
    plain(version).split('-').next().unwrap_or_default()
}

struct Mount {
    point: PathBuf,
}

impl Mount {
    fn attach(dmg: &Path) -> Result<Mount, UpdateError> {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = dmg.parent().ok_or_else(|| UpdateError::Install(format!("could not tell which folder {} is in", dmg.display())))?;
        let point = dir.join(format!(".mount-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir(&point)
            .map_err(|e| UpdateError::Install(format!("could not make a folder to open the disk image in ({}): {e}", point.display())))?;
        let out = Command::new(HDIUTIL)
            .args(["attach", "-nobrowse", "-readonly", "-noautoopen", "-mountpoint"])
            .arg(&point)
            .arg(dmg)
            .stdin(Stdio::null())
            .output();
        let failed = match out {
            Ok(o) if o.status.success() => None,
            Ok(o) => Some(tool_error(&o.stderr)),
            Err(e) => Some(e.to_string()),
        };
        if let Some(why) = failed {
            remove_quietly(&point);
            return Err(UpdateError::Install(format!("the disk image {} could not be opened ({why}); download the update again", dmg.display())));
        }
        Ok(Mount { point })
    }

    fn app(&self) -> Result<PathBuf, UpdateError> {
        app_in(&self.point)
    }
}

fn app_in(point: &Path) -> Result<PathBuf, UpdateError> {
    let name = format!("{}.app", lcc_brand::DISPLAY_NAME);
    let names = std::iter::once(lcc_brand::DISPLAY_NAME).chain(lcc_brand::LEGACY_DISPLAY_NAMES.iter().copied());
    for candidate in names {
        let app = point.join(format!("{candidate}.app"));
        match std::fs::symlink_metadata(&app) {
            Err(_) => continue,
            Ok(m) if m.file_type().is_symlink() => {
                return Err(UpdateError::Install(format!(
                    "{candidate}.app in the disk image is a link, not the app; it is not a release of this app"
                )));
            }
            Ok(m) if !m.is_dir() => return Err(UpdateError::Install(format!("{candidate}.app in the disk image is not an app bundle"))),
            Ok(_) => return Ok(app),
        }
    }
    Err(UpdateError::Install(format!("the disk image has no {name}; it is not a release of this app")))
}

impl Drop for Mount {
    fn drop(&mut self) {
        let detach = |force: bool| {
            let mut cmd = Command::new(HDIUTIL);
            cmd.arg("detach").arg(&self.point).arg("-quiet");
            if force {
                cmd.arg("-force");
            }
            cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success())
        };
        if !detach(false) && !detach(true) {
            log::warn!("updates: could not detach the disk image at {}", self.point.display());
            return;
        }
        if let Err(e) = std::fs::remove_dir(&self.point) {
            log::warn!("updates: {}: {e}", self.point.display());
        }
    }
}

fn copy(from: &Path, to: &Path) -> Result<(), UpdateError> {
    let out = Command::new(DITTO).args(["--norsrc", "--noextattr", "--noacl"]).arg(from).arg(to).stdin(Stdio::null()).output();
    let failed = match out {
        Ok(o) if o.status.success() => return Ok(()),
        Ok(o) => tool_error(&o.stderr),
        Err(e) => e.to_string(),
    };
    remove_quietly(to);
    let dir = to.parent().unwrap_or(to);
    if failed.contains("Read-only file system") {
        return Err(move_first(dir));
    }
    Err(UpdateError::Install(format!(
        "could not copy the new version into {} ({failed}); check that the folder is writable and the disk has room. The installed app was not changed",
        dir.display()
    )))
}

fn move_first(place: &Path) -> UpdateError {
    UpdateError::Install(format!(
        "the app is running from a read-only place ({}), probably straight from its disk image or a download folder macOS keeps apart. Move {}.app to the Applications folder (or another folder you can write to), start it from there and update again",
        place.display(),
        lcc_brand::DISPLAY_NAME
    ))
}

fn check_version(bundle: &Path, version: &str) -> Result<(), UpdateError> {
    let contents = bundle.join("Contents");
    if !std::fs::symlink_metadata(&contents).is_ok_and(|m| m.is_dir()) {
        return Err(UpdateError::Install(
            "the new version's Contents folder is missing or a link; the disk image is not a release of this app".into(),
        ));
    }
    let plist = contents.join("Info.plist");
    let unreadable = |why: String| {
        UpdateError::Install(format!(
            "the new version's Info.plist could not be read ({why}); the disk image is damaged or not a release of this app"
        ))
    };
    let meta = std::fs::symlink_metadata(&plist).map_err(|e| unreadable(e.to_string()))?;
    if !meta.is_file() || meta.len() > MAX_PLIST {
        return Err(unreadable("not a property list file".into()));
    }
    let out = Command::new(PLUTIL)
        .args(["-convert", "xml1", "-o", "-"])
        .arg(&plist)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| unreadable(e.to_string()))?;
    if !out.status.success() {
        return Err(unreadable(tool_error(&out.stderr)));
    }
    let xml = String::from_utf8_lossy(&out.stdout);
    check_plist(&xml, version)?;
    check_system(&xml, system_version().as_deref())
}

fn check_plist(xml: &str, version: &str) -> Result<(), UpdateError> {
    let not_ours =
        |why: &str| UpdateError::Install(format!("the new version's Info.plist {why}; the disk image is damaged or not a release of this app"));
    let found = plist_string(xml, "CFBundleShortVersionString").ok_or_else(|| not_ours("names no version"))?;
    let want = short_version(version);
    if found != want {
        return Err(UpdateError::Install(format!("the disk image holds version {found}, not {want} as the release says; it was not installed")));
    }
    let full = plist_string(xml, "AppFullVersion").ok_or_else(|| not_ours("names no full version (AppFullVersion)"))?;
    let have = Version::parse(&full).map_err(|_| not_ours(&format!("names a full version that can't be read ({full})")))?;
    let want = Version::parse(version)
        .map_err(|_| UpdateError::Install(format!("the release's version {version} can't be read; the update was not installed")))?;
    if have.to_text() != want.to_text() {
        return Err(UpdateError::Install(format!(
            "the disk image holds version {}, not {} as the release says; it was not installed",
            have.to_text(),
            want.to_text()
        )));
    }
    Ok(())
}

fn check_system(xml: &str, have: Option<&str>) -> Result<(), UpdateError> {
    let Some(need) = plist_string(xml, "LSMinimumSystemVersion") else { return Ok(()) };
    let Some(have) = have else {
        log::warn!("updates: could not read this Mac's macOS version; the new version needs {need}");
        return Ok(());
    };
    match system_at_least(have, &need) {
        Some(false) => Err(UpdateError::Install(format!(
            "the new version needs macOS {need} or later, and this Mac runs macOS {have}; it was not installed. The installed version keeps working"
        ))),
        Some(true) => Ok(()),
        None => {
            log::warn!("updates: could not compare this Mac's macOS {have} with the {need} the new version needs");
            Ok(())
        }
    }
}

fn system_at_least(have: &str, need: &str) -> Option<bool> {
    let parts = |v: &str| -> Option<Vec<u32>> {
        let v = v.trim();
        if v.is_empty() {
            return None;
        }
        v.split('.').map(|p| p.parse::<u32>().ok()).collect()
    };
    let (mut have, mut need) = (parts(have)?, parts(need)?);
    let len = have.len().max(need.len());
    have.resize(len, 0);
    need.resize(len, 0);
    Some(have >= need)
}

fn system_version() -> Option<String> {
    let out = Command::new(SW_VERS).arg("-productVersion").stdin(Stdio::null()).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let v = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!v.is_empty()).then_some(v)
}

fn plist_string(xml: &str, key: &str) -> Option<String> {
    let mut depth: usize = 0;
    let mut matched = false;
    let mut rest = xml;
    while let Some(lt) = rest.find('<') {
        rest = rest.get(lt..)?;
        if rest.starts_with("<!--") {
            let end = rest.find("-->")?;
            rest = rest.get(end.checked_add(3)?..)?;
            continue;
        }
        let gt = rest.find('>')?;
        let tag = rest.get(1..gt)?;
        rest = rest.get(gt.checked_add(1)?..)?;
        if tag.starts_with(['?', '!']) {
            continue;
        }
        let open = !tag.ends_with('/');
        let name = tag.trim_end_matches('/').split_whitespace().next().unwrap_or_default();
        if matched {
            if name != "string" || !open {
                return None;
            }
            return Some(unescape(rest.get(..rest.find("</string>")?)?.trim()));
        }
        match name {
            "dict" | "array" if open => depth = depth.saturating_add(1),
            "/dict" | "/array" => depth = depth.saturating_sub(1),
            "key" if open => {
                let end = rest.find("</key>")?;
                matched = depth == 1 && unescape(rest.get(..end)?.trim()) == key;
                rest = rest.get(end.checked_add("</key>".len())?..)?;
            }
            _ => {}
        }
    }
    None
}

fn unescape(text: &str) -> String {
    text.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}

pub(super) fn swap(bundle: &Path, staged: &Path, old: &Path) -> Result<(), UpdateError> {
    if let Err(e) = std::fs::rename(bundle, old) {
        remove_quietly(staged);
        return Err(UpdateError::Install(format!(
            "could not move {} aside to make room for the new version ({e}); it was not changed",
            bundle.display()
        )));
    }
    if let Err(e) = std::fs::rename(staged, bundle) {
        let back = std::fs::rename(old, bundle);
        remove_quietly(staged);
        return Err(UpdateError::Install(match back {
            Ok(()) => format!("could not put the new version in place ({e}); the installed app was put back"),
            Err(back) => format!(
                "could not put the new version in place ({e}), and the previous app could not be moved back ({back}): it is at {}; rename it to {} to use it again",
                old.display(),
                bundle.display()
            ),
        }));
    }
    Ok(())
}

pub(super) fn remove_previous(bundle: Option<&Path>) -> std::io::Result<Option<PathBuf>> {
    let Some(bundle) = bundle.filter(|b| b.is_dir()) else { return Ok(None) };
    let (Some(dir), Some(name)) = (bundle.parent(), bundle.file_name()) else { return Ok(None) };
    let old = dir.join(format!(".{}.old", name.to_string_lossy()));
    match std::fs::symlink_metadata(&old) {
        Ok(m) if m.is_dir() => std::fs::remove_dir_all(&old).map(|()| Some(old)),
        Ok(_) => Ok(None),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn clear(path: &Path) -> Result<(), UpdateError> {
    let removed = match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => Err(e),
        Ok(m) if m.is_dir() => std::fs::remove_dir_all(path),
        Ok(_) => std::fs::remove_file(path),
    };
    removed
        .map_err(|e| UpdateError::Install(format!("could not remove {}, left by an earlier update ({e}); remove it and try again", path.display())))
}

fn remove_quietly(path: &Path) {
    if let Err(e) = clear(path) {
        log::warn!("updates: {e}");
    }
}

fn tool_error(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let text = text.trim();
    let short: String = text.chars().take(300).collect();
    if short.is_empty() { "no details".into() } else { short }
}

fn relaunch(bundle: &Path) -> Result<(), String> {
    Command::new(SH)
        .arg("-c")
        .arg(RELAUNCH)
        .arg("sh")
        .arg(std::process::id().to_string())
        .arg(bundle)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_child| ())
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::install::bundle_of;

    const RELEASE: &str = "1.2.3";

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(tag: &str) -> Scratch {
            static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!("lcc updater {tag} {} {n}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("scratch folder");
            Scratch(dir)
        }

        fn apps(&self) -> PathBuf {
            self.0.join("Apps folder")
        }

        fn cache(&self) -> PathBuf {
            self.0.join("cache dir").join("updates")
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = set_mode(&self.apps(), 0o755);
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn set_mode(path: &Path, mode: u32) -> std::io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
    }

    fn app_name() -> String {
        format!("{}.app", lcc_brand::DISPLAY_NAME)
    }

    fn info_plist(short: &str) -> String {
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
             <plist version=\"1.0\">\n<dict>\n\
             \x20 <key>CFBundleIdentifier</key>\n  <string>{}</string>\n\
             \x20 <key>CFBundleShortVersionString</key>\n  <string>{short}</string>\n\
             \x20 <key>AppFullVersion</key>\n  <string>{short}</string>\n\
             </dict>\n</plist>\n",
            lcc_brand::APP_ID
        )
    }

    fn fake_app(at: &Path, short: Option<&str>, marker: &str) {
        std::fs::create_dir_all(at.join("Contents/MacOS")).expect("bundle folders");
        std::fs::write(at.join("Contents/MacOS/marker"), marker).expect("marker");
        if let Some(short) = short {
            std::fs::write(at.join("Contents/Info.plist"), info_plist(short)).expect("Info.plist");
        }
    }

    fn installed(s: &Scratch) -> PathBuf {
        let app = s.apps().join(app_name());
        fake_app(&app, Some("0.0.1"), "old");
        app
    }

    fn image(s: &Scratch, fill: impl FnOnce(&Path)) -> PathBuf {
        let src = s.0.join("image root");
        std::fs::create_dir_all(&src).expect("image root");
        fill(&src);
        std::fs::create_dir_all(s.cache()).expect("cache folder");
        let dmg = s.cache().join("update image.dmg");
        let out = Command::new("/usr/bin/hdiutil")
            .args(["create", "-quiet", "-ov", "-format", "UDRO", "-fs", "HFS+", "-volname", "Update Test", "-srcfolder"])
            .arg(&src)
            .arg(&dmg)
            .output()
            .expect("hdiutil create runs");
        assert!(out.status.success(), "hdiutil create failed: {}", String::from_utf8_lossy(&out.stderr));
        dmg
    }

    fn marker(app: &Path) -> String {
        std::fs::read_to_string(app.join("Contents/MacOS/marker")).unwrap_or_default()
    }

    fn leftovers(dir: &Path) -> Vec<String> {
        std::fs::read_dir(dir)
            .map(|rd| rd.flatten().map(|e| e.file_name().to_string_lossy().to_string()).filter(|n| n.starts_with('.')).collect())
            .unwrap_or_default()
    }

    fn assert_unmounted(s: &Scratch) {
        let names: Vec<String> =
            std::fs::read_dir(s.cache()).map(|rd| rd.flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect()).unwrap_or_default();
        assert_eq!(names, vec!["update image.dmg".to_string()], "the mount point should be detached and removed");
    }

    fn run(dmg: &Path, bundle: Option<&Path>, version: &str) -> (Result<Outcome, UpdateError>, Vec<PathBuf>) {
        let mut launched = Vec::new();
        let r = install_dmg_at(dmg, bundle, version, &mut |p: &Path| {
            launched.push(p.to_path_buf());
            Ok(())
        });
        (r, launched)
    }

    #[test]
    fn an_image_from_before_a_rename_is_found_under_the_earlier_name() {
        let s = Scratch::new("legacy name");
        let Some(old) = lcc_brand::LEGACY_DISPLAY_NAMES.first() else {
            return;
        };
        std::fs::create_dir_all(s.0.join(format!("{old}.app"))).expect("old bundle");
        assert_eq!(app_in(&s.0).expect("found"), s.0.join(format!("{old}.app")));
        std::fs::create_dir_all(s.0.join(app_name())).expect("bundle");
        assert_eq!(app_in(&s.0).expect("found"), s.0.join(app_name()));
    }

    #[test]
    fn an_image_without_the_app_or_with_a_link_in_its_place_is_refused() {
        let s = Scratch::new("no app");
        assert!(app_in(&s.0).is_err(), "an empty image holds no release");
        std::fs::create_dir_all(s.0.join("Other.app")).expect("other bundle");
        assert!(app_in(&s.0).is_err(), "another app is not ours");
        std::os::unix::fs::symlink(s.0.join("Other.app"), s.0.join(app_name())).expect("link");
        assert!(app_in(&s.0).is_err(), "a link in the app's place is refused");
    }

    #[test]
    fn a_program_outside_an_app_bundle_has_no_bundle() {
        assert_eq!(bundle_of(Path::new("/Users/me/src/app/target/release/app")), None);
        assert_eq!(bundle_of(Path::new("/Users/me/Apps/X.app/Contents/MacOS/X")), Some(PathBuf::from("/Users/me/Apps/X.app")),);
    }

    #[test]
    fn a_program_outside_an_app_bundle_is_refused_with_the_release_page() {
        let s = Scratch::new("no bundle");
        let dmg = image(&s, |root| fake_app(&root.join(app_name()), Some(RELEASE), "new"));
        let (r, launched) = run(&dmg, None, RELEASE);
        let err = r.expect_err("nothing to replace outside a bundle");
        let text = err.to_string();
        assert!(text.contains(&format!("/releases/tag/v{RELEASE}")), "the error should point to the release page: {text}");
        assert!(launched.is_empty(), "nothing should be started");
        assert_unmounted(&s);
    }

    #[test]
    fn an_install_in_folders_with_spaces_replaces_the_app_and_relaunches_it() {
        let s = Scratch::new("ok");
        let app = installed(&s);
        let dmg = image(&s, |root| fake_app(&root.join(app_name()), Some(RELEASE), "new"));
        let (r, launched) = run(&dmg, Some(&app), RELEASE);
        let out = r.expect("the install succeeds");
        assert!(out.exit, "the app has to quit so the new one can start");
        assert_eq!(marker(&app), "new", "the new bundle should be in place");
        assert_eq!(launched, vec![app.clone()], "the installed bundle should be started again");
        let old = s.apps().join(format!(".{}.old", app_name()));
        assert_eq!(leftovers(&s.apps()), vec![format!(".{}.old", app_name())], "only the previous app is kept");
        assert_eq!(marker(&old), "old");
        assert_unmounted(&s);
        assert_eq!(remove_previous(Some(&app)).expect("removed"), Some(old));
        assert!(leftovers(&s.apps()).is_empty(), "no .partial or .old should be left: {:?}", leftovers(&s.apps()));
        assert_eq!(marker(&app), "new");
        assert_eq!(remove_previous(Some(&app)).expect("nothing to do"), None);
    }

    #[test]
    fn the_previous_app_is_deleted_only_as_a_real_folder_beside_the_bundle() {
        let s = Scratch::new("previous");
        let app = installed(&s);
        let old = s.apps().join(format!(".{}.old", app_name()));
        let elsewhere = s.0.join("elsewhere");
        fake_app(&elsewhere, Some("0.0.1"), "keep");
        std::os::unix::fs::symlink(&elsewhere, &old).expect("link");
        assert_eq!(remove_previous(Some(&app)).expect("left alone"), None);
        assert_eq!(marker(&elsewhere), "keep", "what the link points to is not touched");
        std::fs::remove_file(&old).expect("unlink");
        std::fs::write(&old, "a file").expect("file");
        assert_eq!(remove_previous(Some(&app)).expect("left alone"), None);
        assert!(old.is_file());
        assert_eq!(remove_previous(None).expect("no bundle"), None);
    }

    #[test]
    fn a_new_bundle_that_needs_a_newer_macos_is_refused() {
        let plist =
            |min: &str| info_plist(RELEASE).replace("</dict>", &format!("  <key>LSMinimumSystemVersion</key>\n  <string>{min}</string>\n</dict>"));
        let err = check_system(&plist("15.0"), Some("14.6.1")).expect_err("15.0 is newer than 14.6.1");
        assert!(err.to_string().contains("15.0") && err.to_string().contains("14.6.1"), "{err}");
        assert!(check_system(&plist("11.0"), Some("14.6.1")).is_ok());
        assert!(check_system(&plist("14.6.1"), Some("14.6.1")).is_ok(), "the same version runs");
        assert!(check_system(&plist("14.6.2"), Some("14.6.1")).is_err(), "a newer patch release doesn't");
        assert!(check_system(&plist("14"), Some("14.0.0")).is_ok(), "missing parts are 0");
        assert!(check_system(&plist("14.1"), Some("14")).is_err());
        assert!(check_system(&plist("10.15"), Some("11.0")).is_ok(), "compared as numbers, not text");
        assert!(check_system(&info_plist(RELEASE), Some("11.0")).is_ok(), "no minimum: nothing to check");
        assert!(check_system(&plist("15.0"), None).is_ok());
        assert!(check_system(&plist("fifteen"), Some("14.6.1")).is_ok());
        assert!(check_system(&plist("15.0"), Some("")).is_ok());
        assert_eq!(system_at_least("14.6.1", "15.0"), Some(false));
        assert_eq!(system_at_least("15.0", "15.0"), Some(true));
        assert_eq!(system_at_least("1.2.x", "1.0"), None);
        let s = Scratch::new("too new");
        let app = installed(&s);
        let dmg = image(&s, |root| {
            let new = root.join(app_name());
            fake_app(&new, None, "new");
            std::fs::write(new.join("Contents/Info.plist"), plist("999.0")).expect("Info.plist");
        });
        let (r, launched) = run(&dmg, Some(&app), RELEASE);
        let err = r.expect_err("no Mac runs macOS 999");
        assert!(err.to_string().contains("999.0"), "{err}");
        assert_eq!(marker(&app), "old");
        assert!(launched.is_empty());
        assert!(leftovers(&s.apps()).is_empty(), "nothing should be left behind: {:?}", leftovers(&s.apps()));
        assert_unmounted(&s);
    }

    #[test]
    fn an_unwritable_target_folder_leaves_the_installed_app_unchanged() {
        let s = Scratch::new("read only");
        let app = installed(&s);
        let dmg = image(&s, |root| fake_app(&root.join(app_name()), Some(RELEASE), "new"));
        set_mode(&s.apps(), 0o555).expect("make the folder read-only");
        let (r, launched) = run(&dmg, Some(&app), RELEASE);
        set_mode(&s.apps(), 0o755).expect("make the folder writable again");
        assert!(r.is_err(), "copying into a read-only folder should fail");
        assert_eq!(marker(&app), "old", "the installed app should be untouched");
        assert!(launched.is_empty());
        assert!(leftovers(&s.apps()).is_empty(), "nothing should be left behind: {:?}", leftovers(&s.apps()));
        assert_unmounted(&s);
    }

    #[test]
    fn a_new_bundle_without_info_plist_is_refused_and_cleaned_up() {
        let s = Scratch::new("no plist");
        let app = installed(&s);
        let dmg = image(&s, |root| fake_app(&root.join(app_name()), None, "new"));
        let (r, launched) = run(&dmg, Some(&app), RELEASE);
        let err = r.expect_err("a bundle without Info.plist is not an app");
        assert!(err.to_string().contains("Info.plist"), "{err}");
        assert_eq!(marker(&app), "old", "the installed app should be untouched");
        assert!(launched.is_empty());
        assert!(leftovers(&s.apps()).is_empty(), "nothing should be left behind: {:?}", leftovers(&s.apps()));
        assert_unmounted(&s);
    }

    #[test]
    fn an_update_replaces_the_cli_and_its_fonts_and_a_running_cli_finishes() {
        use std::io::{BufRead, Read, Write};
        fn fake_cli(app: &Path, font: &str, script: &str) -> PathBuf {
            let face = app.join("Contents/Resources/fonts/face/Face.ttf");
            std::fs::create_dir_all(face.parent().unwrap()).unwrap();
            std::fs::write(&face, font).unwrap();
            let cli = app.join("Contents/MacOS").join(lcc_brand::CLI_BINARY);
            std::fs::write(&cli, script).unwrap();
            set_mode(&cli, 0o755).unwrap();
            cli
        }
        let s = Scratch::new("cli");
        let app = installed(&s);
        let reads_font =
            "#!/bin/sh\nfont=$(cat \"$(dirname \"$0\")/../Resources/fonts/face/Face.ttf\")\necho started\nread line\necho \"$line with $font\"\n";
        let cli = fake_cli(&app, "old font", reads_font);
        let mut running = Command::new(&cli).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).spawn().unwrap();
        let mut out = std::io::BufReader::new(running.stdout.take().unwrap());
        let mut first = String::new();
        out.read_line(&mut first).unwrap();
        assert_eq!(first, "started\n", "the old CLI is running before the update");
        let mut held = [std::fs::File::open(&cli).unwrap(), std::fs::File::open(app.join("Contents/Resources/fonts/face/Face.ttf")).unwrap()];

        let dmg = image(&s, |root| {
            let new = root.join(app_name());
            fake_app(&new, Some(RELEASE), "new");
            fake_cli(&new, "new font", "#!/bin/sh\necho \"new cli with $(cat \"$(dirname \"$0\")/../Resources/fonts/face/Face.ttf\")\"\n");
        });
        let (r, _) = run(&dmg, Some(&app), RELEASE);
        r.expect("the install succeeds");
        let held: Vec<String> = held
            .iter_mut()
            .map(|f| {
                let mut text = String::new();
                f.read_to_string(&mut text).unwrap();
                text
            })
            .collect();
        assert_eq!(held, [reads_font, "old font"], "the old bundle's files are moved aside whole, never overwritten in place");

        writeln!(running.stdin.take().unwrap(), "done").unwrap();
        let mut rest = String::new();
        out.read_to_string(&mut rest).unwrap();
        assert!(running.wait().unwrap().success(), "the CLI running during the update exits normally");
        assert_eq!(rest, "done with old font\n", "the running CLI finishes with what it read at start");
        let fresh = Command::new(&cli).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&fresh.stdout), "new cli with new font\n", "the next start runs the new CLI and fonts");
        assert_eq!(leftovers(&s.apps()), vec![format!(".{}.old", app_name())], "only the previous app is kept, until the new one starts");
    }

    #[test]
    fn a_failed_swap_puts_the_old_app_back() {
        let s = Scratch::new("swap");
        let app = installed(&s);
        let staged = s.apps().join(format!(".{}.partial", app_name()));
        let old = s.apps().join(format!(".{}.old", app_name()));
        let err = swap(&app, &staged, &old).expect_err("nothing to move in");
        assert!(matches!(err, UpdateError::Install(_)), "{err}");
        assert_eq!(marker(&app), "old", "the old app should be back in place");
        assert!(leftovers(&s.apps()).is_empty(), "nothing should be left behind: {:?}", leftovers(&s.apps()));
    }

    #[test]
    fn an_image_whose_app_has_another_name_is_refused() {
        let s = Scratch::new("other name");
        let app = installed(&s);
        let dmg = image(&s, |root| fake_app(&root.join("Something Else.app"), Some(RELEASE), "new"));
        let (r, launched) = run(&dmg, Some(&app), RELEASE);
        let err = r.expect_err("only the app with our name is taken");
        assert!(err.to_string().contains(&app_name()), "the error should name the app it looked for: {err}");
        assert_eq!(marker(&app), "old");
        assert!(launched.is_empty());
        assert!(leftovers(&s.apps()).is_empty(), "nothing should be copied: {:?}", leftovers(&s.apps()));
        assert_unmounted(&s);
    }

    #[test]
    fn an_image_whose_app_is_a_symlink_is_refused() {
        let s = Scratch::new("symlink");
        let app = installed(&s);
        let elsewhere = s.0.join("elsewhere").join(app_name());
        fake_app(&elsewhere, Some(RELEASE), "new");
        let dmg = image(&s, |root| std::os::unix::fs::symlink(&elsewhere, root.join(app_name())).expect("symlink"));
        let (r, launched) = run(&dmg, Some(&app), RELEASE);
        let err = r.expect_err("a symlink is not the app");
        assert!(err.to_string().contains("link"), "{err}");
        assert_eq!(marker(&app), "old");
        assert!(launched.is_empty());
        assert!(leftovers(&s.apps()).is_empty(), "nothing should be copied: {:?}", leftovers(&s.apps()));
        assert_unmounted(&s);
    }

    #[test]
    fn a_new_bundle_with_another_version_is_refused() {
        let s = Scratch::new("version");
        let app = installed(&s);
        let dmg = image(&s, |root| fake_app(&root.join(app_name()), Some("1.2.4"), "new"));
        let (r, launched) = run(&dmg, Some(&app), RELEASE);
        let err = r.expect_err("the image holds another version than the release");
        let text = err.to_string();
        assert!(text.contains("1.2.4") && text.contains(RELEASE), "the error should name both versions: {text}");
        assert_eq!(marker(&app), "old");
        assert!(launched.is_empty());
        assert!(leftovers(&s.apps()).is_empty(), "nothing should be left behind: {:?}", leftovers(&s.apps()));
        assert_unmounted(&s);
    }

    #[test]
    #[ignore = "installs a real build over a scratch copy and starts it; run by hand"]
    fn a_real_build_is_replaced_in_place_and_started_again() {
        let path = |key: &str| PathBuf::from(std::env::var_os(key).unwrap_or_else(|| panic!("set {key}")));
        let (dmg, bundle, cfg, lib) =
            (path("UPDATER_TEST_DMG"), path("UPDATER_TEST_BUNDLE"), path("UPDATER_TEST_CONFIG_DIR"), path("UPDATER_TEST_LIBRARY"));
        let version = std::env::var("UPDATER_TEST_VERSION").expect("set UPDATER_TEST_VERSION");
        assert!(!bundle.starts_with("/Applications"), "run this on a scratch copy, never on /Applications");
        let prefs: serde_json::Value =
            std::fs::read_to_string(cfg.join("updates.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        let readable = prefs.get("version").is_none_or(|v| v.as_u64() == Some(1));
        assert!(
            readable && prefs.pointer("/updates/checkAtStartup") == Some(&serde_json::Value::Bool(false)),
            "write {{\"version\": 1, \"updates\": {{\"checkAtStartup\": false}}}} to {}/updates.json first",
            cfg.display()
        );
        let mut launch = |b: &Path| {
            Command::new("/usr/bin/open")
                .arg("-n")
                .arg("--env")
                .arg(format!("{}_CONFIG_DIR={}", lcc_brand::ENV_PREFIX, cfg.display()))
                .arg(b)
                .arg("--args")
                .arg("--library")
                .arg(&lib)
                .status()
                .map_err(|e| e.to_string())
                .and_then(|s| if s.success() { Ok(()) } else { Err(format!("open exited with {s}")) })
        };
        let out = install_dmg_at(&dmg, Some(&bundle), &version, &mut launch).expect("the install succeeds");
        println!("{}", out.message);
        let plist = std::fs::read_to_string(bundle.join("Contents/Info.plist")).unwrap_or_default();
        assert_eq!(plist_string(&plist, "CFBundleShortVersionString").as_deref(), Some(short_version(&version)));
        assert!(leftovers(bundle.parent().expect("a folder")).iter().all(|n| !n.ends_with(".partial")));
    }

    #[test]
    fn a_new_bundle_of_another_prerelease_is_refused() {
        let s = Scratch::new("prerelease");
        let app = installed(&s);
        let dmg = image(&s, |root| {
            let new = root.join(app_name());
            fake_app(&new, None, "new");
            let plist = info_plist(RELEASE).replace("<string>1.2.3</string>\n</dict>", "<string>1.2.3-rc.1</string>\n</dict>");
            std::fs::write(new.join("Contents/Info.plist"), plist).expect("Info.plist");
        });
        let (r, launched) = run(&dmg, Some(&app), "1.2.3-rc.2");
        let err = r.expect_err("rc.1 is not the release rc.2");
        assert!(err.to_string().contains("1.2.3-rc.1") && err.to_string().contains("1.2.3-rc.2"), "{err}");
        assert_eq!(marker(&app), "old");
        assert!(launched.is_empty());
        assert!(leftovers(&s.apps()).is_empty(), "nothing should be left behind: {:?}", leftovers(&s.apps()));
        assert_unmounted(&s);
    }

    #[test]
    fn a_plist_without_a_readable_full_version_is_refused() {
        let with = |full: Option<&str>| {
            let plist = info_plist(RELEASE);
            let start = plist.find("  <key>AppFullVersion</key>").expect("the helper writes it");
            let end = start + plist[start..].find("</string>\n").expect("its value") + "</string>\n".len();
            match full {
                Some(v) => format!("{}  <key>AppFullVersion</key>\n  <string>{v}</string>\n{}", &plist[..start], &plist[end..]),
                None => format!("{}{}", &plist[..start], &plist[end..]),
            }
        };
        assert!(check_plist(&with(Some(RELEASE)), RELEASE).is_ok());
        let err = check_plist(&with(None), RELEASE).expect_err("no full version");
        assert!(err.to_string().contains("AppFullVersion"), "{err}");
        assert!(check_plist(&with(Some("one point two")), RELEASE).is_err(), "an unreadable full version");
        assert!(check_plist(&with(Some("1.2.3-rc.1")), RELEASE).is_err(), "a prerelease of the release");
        assert!(check_plist(&with(Some("1.2.3")), "1.2.3-rc.1").is_err(), "the release, for its prerelease");
        assert!(check_plist(&with(Some(RELEASE)), "v1.2.3").is_ok(), "a tag's leading v");
    }

    #[test]
    fn the_packaged_info_plist_names_the_version_the_update_check_expects() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        if !Path::new("/bin/bash").is_file() {
            lcc_testkit::skip!(System, "no /bin/bash to run the packaging's renderer");
            return;
        }
        let s = Scratch::new("render");
        let render = |version: &str| -> String {
            let out = s.0.join(format!("Info {version}.plist"));
            let run = Command::new("/bin/bash")
                .arg("-c")
                .arg(". packaging/env.sh && brand_render packaging/macos/Info.plist.in \"$1\"")
                .arg("render")
                .arg(&out)
                .current_dir(&root)
                .env("PACKAGE_VERSION", version)
                .env("DIST", s.0.join("dist"))
                .env("BUILD_SHA", "0000000")
                .env("BUILD_DATE", "2026-01-01")
                .env_remove("BRAND_FILE")
                .output()
                .expect("bash runs");
            assert!(run.status.success(), "brand_render failed: {}", String::from_utf8_lossy(&run.stderr));
            std::fs::read_to_string(&out).expect("rendered")
        };
        for version in ["1.2.3", "26.48.2", "1.2.3-rc.1", "2.0.0-beta.2+build.7", "1.2.3+build.5"] {
            let xml = render(version);
            check_plist(&xml, version).unwrap_or_else(|e| panic!("{version}: {e}"));
            check_plist(&xml, &format!("v{version}")).unwrap_or_else(|e| panic!("v{version}: {e}"));
            assert_eq!(plist_string(&xml, "CFBundleVersion").as_deref(), Some(short_version(version)), "{version}");
        }
        let rc1 = render("1.2.3-rc.1");
        assert!(check_plist(&rc1, "1.2.3-rc.2").is_err() && check_plist(&rc1, "1.2.3").is_err());
        assert!(check_plist(&render("1.2.3"), "1.2.4").is_err());
    }

    #[test]
    fn a_new_bundle_whose_contents_is_a_symlink_is_refused() {
        let s = Scratch::new("contents link");
        let app = installed(&s);
        let elsewhere = s.0.join("elsewhere");
        fake_app(&elsewhere, Some(RELEASE), "new");
        let dmg = image(&s, |root| {
            let new = root.join(app_name());
            std::fs::create_dir_all(&new).expect("bundle folder");
            std::os::unix::fs::symlink(elsewhere.join("Contents"), new.join("Contents")).expect("symlink");
        });
        let (r, launched) = run(&dmg, Some(&app), RELEASE);
        let err = r.expect_err("a Contents that is a link is not this app's");
        assert!(err.to_string().contains("Contents"), "{err}");
        assert_eq!(marker(&app), "old");
        assert!(launched.is_empty());
        assert!(leftovers(&s.apps()).is_empty(), "nothing should be left behind: {:?}", leftovers(&s.apps()));
        assert_unmounted(&s);
    }

    #[test]
    fn an_app_run_from_a_translocated_copy_is_told_to_move_first() {
        let s = Scratch::new("translocated");
        let app = s.0.join("AppTranslocation").join("5D3F").join("d").join(app_name());
        fake_app(&app, Some("0.0.1"), "old");
        let dmg = image(&s, |root| fake_app(&root.join(app_name()), Some(RELEASE), "new"));
        let (r, launched) = run(&dmg, Some(&app), RELEASE);
        let err = r.expect_err("a translocated copy is read-only and temporary");
        assert!(err.to_string().contains("Applications"), "the error should say where to move the app: {err}");
        assert_eq!(marker(&app), "old");
        assert!(launched.is_empty());
    }

    #[test]
    fn an_app_on_a_read_only_disk_is_told_to_move_first() {
        let s = Scratch::new("read-only disk");
        let ro = s.0.join("ro image");
        fake_app(&ro.join(app_name()), Some("0.0.1"), "old");
        let ro_dmg = s.0.join("ro.dmg");
        let out = Command::new("/usr/bin/hdiutil")
            .args(["create", "-quiet", "-ov", "-format", "UDRO", "-fs", "HFS+", "-volname", "RO Test", "-srcfolder"])
            .arg(&ro)
            .arg(&ro_dmg)
            .output()
            .expect("hdiutil create runs");
        assert!(out.status.success(), "hdiutil create failed: {}", String::from_utf8_lossy(&out.stderr));
        let mounted = Mount::attach(&ro_dmg).expect("mount the read-only disk");
        let app = mounted.point.join(app_name());
        let dmg = image(&s, |root| fake_app(&root.join(app_name()), Some(RELEASE), "new"));
        let (r, launched) = run(&dmg, Some(&app), RELEASE);
        let err = r.expect_err("a read-only disk can't take the new version");
        assert!(err.to_string().contains("Applications"), "the error should say where to move the app: {err}");
        assert_eq!(marker(&app), "old");
        assert!(launched.is_empty());
        assert_unmounted(&s);
    }

    #[test]
    fn only_top_level_keys_are_read_from_info_plist() {
        let xml = "<plist version=\"1.0\"><dict>\
                   <key>UTExportedTypeDeclarations</key><array><dict>\
                   <key>CFBundleShortVersionString</key><string>9.9.9</string>\
                   </dict></array>\
                   <!-- old > <key>CFBundleShortVersionString</key><string>8.8.8</string> -->\
                   <key>CFBundleShortVersionString</key><string>1.2.3</string>\
                   </dict></plist>";
        assert_eq!(plist_string(xml, "CFBundleShortVersionString").as_deref(), Some("1.2.3"));
        let nested_only = "<plist><dict><key>A</key><dict><key>CFBundleShortVersionString</key><string>9.9.9</string></dict></dict></plist>";
        assert_eq!(plist_string(nested_only, "CFBundleShortVersionString"), None, "a nested key is not the bundle's");
    }

    #[test]
    fn the_version_is_read_from_an_xml_info_plist() {
        let xml = info_plist("2.0.1");
        assert_eq!(plist_string(&xml, "CFBundleShortVersionString").as_deref(), Some("2.0.1"));
        assert_eq!(plist_string(&xml, "CFBundleIdentifier").as_deref(), Some(lcc_brand::APP_ID));
        assert_eq!(plist_string(&xml, "CFBundleVersion"), None, "a missing key is None");
        assert_eq!(plist_string("<key>CFBundleShortVersionString</key><true/>", "CFBundleShortVersionString"), None);
        assert_eq!(plist_string("<key>CFBundleShortVersionString</key><string>1.0", "CFBundleShortVersionString"), None);
    }

    #[test]
    fn the_install_runs_no_terminal_and_calls_its_tools_by_absolute_path() {
        let sources = [include_str!("../install.rs"), include_str!("macos.rs")];
        for needle in [concat!("osa", "script"), concat!("\"Term", "inal\""), concat!("do ", "script")] {
            assert!(sources.iter().all(|s| !s.contains(needle)), "the install must not use {needle}");
        }
        assert!(!RELAUNCH.contains(" sleep ") && RELAUNCH.contains("/usr/bin/open"), "the relaunch calls its tools by absolute path");
        for tool in [HDIUTIL, DITTO, PLUTIL, SH, SW_VERS] {
            assert!(tool.starts_with('/'), "{tool} must be an absolute path");
        }
        for tool in ["hdiutil", "ditto", "open", "plutil"] {
            let bare = format!("Command::new(\"{tool}\")");
            assert!(sources.iter().all(|s| !s.contains(&bare)), "{tool} must be called by absolute path");
        }
    }
}
