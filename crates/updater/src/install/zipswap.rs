use std::fs::{self, File, TryLockError};
use std::io::{self, BufReader, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::error::UpdateError;

pub const OLD_SUFFIX: &str = ".update-old";

pub const FAILED_SUFFIX: &str = ".update-failed";

pub const AFTER_UPDATE: &str = "AFTER_UPDATE";

pub const WINDOW_RETRY: &str = "WINDOW_RETRY";

const LOCK_SUFFIX: &str = ".lock";

const TMP_SUFFIX: &str = ".tmp";

pub const MAX_ENTRIES: usize = 4096;

pub const MAX_UNPACKED: u64 = 4 << 30;

const MAX_MANIFEST_BYTES: u64 = 1 << 20;

const RETRY_FOR: Duration = Duration::from_secs(3);

const LEFTOVER_WAIT: Duration = Duration::from_secs(10);
const RETRY_PAUSE: Duration = Duration::from_millis(100);

fn folded(name: &str) -> String {
    name.to_lowercase()
}

fn stem(exe_name: &str) -> String {
    Path::new(exe_name).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default()
}

fn stage_prefix(exe_name: &str) -> String {
    format!(".{}-update-", stem(exe_name))
}

pub fn manifest_path(dir: &Path, exe_name: &str) -> PathBuf {
    dir.join(format!(".{}-update.json", stem(exe_name)))
}

fn with_suffix(file: &Path, suffix: &str) -> PathBuf {
    let mut name = file.file_name().map(|n| n.to_os_string()).unwrap_or_default();
    name.push(suffix);
    file.with_file_name(name)
}

fn old_path(file: &Path) -> PathBuf {
    with_suffix(file, OLD_SUFFIX)
}

fn failed_path(file: &Path) -> PathBuf {
    with_suffix(file, FAILED_SUFFIX)
}

fn install_error(what: impl std::fmt::Display) -> UpdateError {
    UpdateError::Install(what.to_string())
}

pub fn writable(dir: &Path, exe_name: &str) -> bool {
    let probe = dir.join(format!("{}probe-{}", stage_prefix(exe_name), std::process::id()));
    match File::options().write(true).create_new(true).open(&probe) {
        Ok(f) => {
            drop(f);
            let _ = fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

fn safe_name(part: &str) -> bool {
    const RESERVED: [&str; 4] = ["con", "prn", "aux", "nul"];
    if part.is_empty() || part.ends_with('.') || part.ends_with(' ') {
        return false;
    }
    if part.chars().any(|c| c.is_control() || matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|')) {
        return false;
    }
    let base = folded(part.split('.').next().unwrap_or(part).trim_end());
    let numbered = |prefix: &str| base.strip_prefix(prefix).is_some_and(|n| n.len() == 1 && n.chars().all(|c| c.is_ascii_digit()));
    !(RESERVED.contains(&base.as_str()) || numbered("com") || numbered("lpt"))
}

fn safe_relative(path: &Path) -> bool {
    path.components().count() > 0 && path.components().all(|c| matches!(c, Component::Normal(n) if n.to_str().is_some_and(safe_name)))
}

fn is_program(rel: &Path, exe_name: &str) -> bool {
    rel.components().count() == 1 && rel.to_string_lossy().eq_ignore_ascii_case(exe_name)
}

fn updater_name(name: &str, exe_name: &str) -> bool {
    let name = folded(name);
    name.ends_with(OLD_SUFFIX)
        || name.ends_with(FAILED_SUFFIX)
        || name.starts_with(&folded(&stage_prefix(exe_name)))
        || name.starts_with(&folded(&format!(".{}-update.json", stem(exe_name))))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Swapping,
    Swapped,
    Confirmed,
    Undone,
}

impl State {
    fn text(self) -> &'static str {
        match self {
            State::Swapping => "swapping",
            State::Swapped => "swapped",
            State::Confirmed => "confirmed",
            State::Undone => "undone",
        }
    }

    fn parse(s: &str) -> Option<State> {
        [State::Swapping, State::Swapped, State::Confirmed, State::Undone].into_iter().find(|st| st.text() == s)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Manifest {
    from: String,
    to: String,
    files: Vec<PathBuf>,
    added: Vec<PathBuf>,
    state: State,
    attempts: u32,
}

impl Manifest {
    fn to_json(&self) -> String {
        let text = |list: &[PathBuf]| -> Vec<String> {
            list.iter().map(|p| p.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/")).collect()
        };
        json!({"from": self.from, "to": self.to, "files": text(&self.files), "added": text(&self.added), "state": self.state.text(), "attempts": self.attempts})
            .to_string()
    }

    fn paths(v: &Value) -> Option<Vec<PathBuf>> {
        let list = v.as_array()?;
        if list.len() > MAX_ENTRIES {
            return None;
        }
        list.iter()
            .map(|f| {
                let s = f.as_str()?;
                s.split('/').all(safe_name).then(|| s.split('/').collect::<PathBuf>())
            })
            .collect()
    }

    fn parse(text: &str) -> Option<Manifest> {
        let v: Value = serde_json::from_str(text).ok()?;
        let files = Manifest::paths(v.get("files")?)?;
        let added = Manifest::paths(v.get("added")?)?;
        if !added.iter().all(|a| files.contains(a)) {
            return None;
        }
        Some(Manifest {
            from: v.get("from")?.as_str()?.to_string(),
            to: v.get("to")?.as_str()?.to_string(),
            files,
            added,
            state: State::parse(v.get("state")?.as_str()?)?,
            attempts: v.get("attempts")?.as_u64().and_then(|n| u32::try_from(n).ok())?,
        })
    }
}

struct Held {
    lock: File,
    path: PathBuf,
}

fn lock(path: &Path) -> io::Result<Option<File>> {
    let mut options = File::options();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.attributes(0x2);
    }
    let file = options.open(with_suffix(path, LOCK_SUFFIX))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(e),
    }
}

impl Held {
    fn create(path: &Path) -> io::Result<Held> {
        let lock = lock(path)?.ok_or_else(|| io::Error::new(io::ErrorKind::WouldBlock, "the update's manifest is locked"))?;
        if path.exists() {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, "an update's manifest is already there"));
        }
        Ok(Held { lock, path: path.to_path_buf() })
    }

    fn open(path: &Path) -> io::Result<Option<Held>> {
        let tmp = with_suffix(path, TMP_SUFFIX);
        if !path.exists() && !tmp.exists() {
            return Ok(None);
        }
        let Some(lock) = lock(path)? else { return Ok(None) };
        if !path.exists() {
            let whole = fs::read(&tmp).ok().and_then(|b| String::from_utf8(b).ok()).and_then(|t| Manifest::parse(&t)).is_some();
            if !whole || fs::rename(&tmp, path).is_err() {
                let _ = fs::remove_file(&tmp);
                return Ok(None);
            }
            log::warn!("updates: {} was restored from its last write", path.display());
        }
        Ok(Some(Held { lock, path: path.to_path_buf() }))
    }

    fn read(&self) -> io::Result<Option<Manifest>> {
        let mut bytes = Vec::new();
        File::open(&self.path)?.take(MAX_MANIFEST_BYTES).read_to_end(&mut bytes)?;
        Ok(String::from_utf8(bytes).ok().and_then(|text| Manifest::parse(&text)))
    }

    fn write(&self, m: &Manifest) -> io::Result<()> {
        let text = m.to_json();
        if text.len() as u64 > MAX_MANIFEST_BYTES {
            return Err(io::Error::other(format!("the update lists more than {} KB of file names", MAX_MANIFEST_BYTES >> 10)));
        }
        let tmp = with_suffix(&self.path, TMP_SUFFIX);
        let mut file = File::create(&tmp)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        drop(file);
        retry(|| fs::rename(&tmp, &self.path))
    }

    fn remove(self) {
        let Held { lock, path } = self;
        let _ = fs::remove_file(with_suffix(&path, TMP_SUFFIX));
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => log::warn!("updates: could not delete {}: {e}", path.display()),
        }
        drop(lock);
    }
}

fn contents(held: Held) -> Option<(Held, Manifest)> {
    match held.read() {
        Ok(Some(m)) => Some((held, m)),
        Ok(None) => {
            log::warn!("updates: {} is not an update manifest that can be read; deleted", held.path.display());
            held.remove();
            None
        }
        Err(e) => {
            log::warn!("updates: could not read {}: {e}", held.path.display());
            None
        }
    }
}

static RUNNING: Mutex<Vec<Held>> = Mutex::new(Vec::new());

fn keep_running(held: Held) {
    RUNNING.lock().unwrap_or_else(PoisonError::into_inner).push(held);
}

fn take_running(path: &Path) -> Option<Held> {
    let mut list = RUNNING.lock().unwrap_or_else(PoisonError::into_inner);
    let i = list.iter().position(|h| h.path == path)?;
    Some(list.swap_remove(i))
}

pub fn swap_in(
    zip: &Path,
    dir: &Path,
    exe_name: &str,
    from: &str,
    to: &str,
    start: &mut dyn FnMut(&Path) -> Result<(), String>,
) -> Result<usize, UpdateError> {
    let manifest = manifest_path(dir, exe_name);
    if manifest.exists() {
        clean_up(dir, exe_name);
        if manifest.exists() {
            return Err(install_error(
                "the last update of this copy isn't finished (a file of it is still in use); quit every copy of the app, start it again, then try again",
            ));
        }
    }
    let stage = dir.join(format!("{}{}", stage_prefix(exe_name), std::process::id()));
    if stage.exists() {
        fs::remove_dir_all(&stage).map_err(|e| install_error(format!("could not clear {}: {e}", stage.display())))?;
    }
    fs::create_dir(&stage).map_err(|e| install_error(format!("could not unpack the update beside the program ({}): {e}", stage.display())))?;
    let result = unpack(zip, &stage, exe_name).and_then(|files| swap_and_start(&stage, dir, exe_name, files, from, to, start));
    if let Err(e) = fs::remove_dir_all(&stage) {
        log::warn!("updates: could not delete {}: {e}", stage.display());
    }
    result
}

fn swap_and_start(
    stage: &Path,
    dir: &Path,
    exe_name: &str,
    files: Vec<PathBuf>,
    from: &str,
    to: &str,
    start: &mut dyn FnMut(&Path) -> Result<(), String>,
) -> Result<usize, UpdateError> {
    let path = manifest_path(dir, exe_name);
    let held = Held::create(&path).map_err(|e| install_error(format!("could not write {}: {e}", path.display())))?;
    let added = files.iter().filter(|f| !dir.join(f).exists()).cloned().collect();
    let mut m = Manifest { from: from.to_string(), to: to.to_string(), files, added, state: State::Swapping, attempts: 0 };
    if let Err(e) = held.write(&m) {
        held.remove();
        return Err(install_error(format!("could not write {}: {e}", path.display())));
    }
    let mut moved = Vec::new();
    let swapped = swap(stage, dir, &m.files, &mut moved)
        .and_then(|()| {
            m.state = State::Swapped;
            held.write(&m).map_err(|e| install_error(format!("could not write {}: {e}", path.display())))
        })
        .and_then(|()| {
            let exe =
                m.files.iter().find(|f| is_program(f, exe_name)).map(|f| dir.join(f)).ok_or_else(|| install_error("the update has no program"))?;
            start(&exe).map_err(|e| install_error(format!("the new version could not be started ({e})")))
        });
    match swapped {
        Ok(()) => {
            drop(held);
            Ok(m.files.len())
        }
        Err(e) => {
            let problems = roll_back(&moved);
            held.remove();
            let e = match e {
                UpdateError::Install(why) => why,
                other => other.to_string(),
            };
            if problems.is_empty() {
                Err(install_error(format!("{e}; this copy was left as it was")))
            } else {
                Err(install_error(format!("{e}; putting the previous files back also failed: {}", problems.join("; "))))
            }
        }
    }
}

fn unpack(zip: &Path, stage: &Path, exe_name: &str) -> Result<Vec<PathBuf>, UpdateError> {
    let file = File::open(zip).map_err(|e| install_error(format!("could not open {}: {e}", zip.display())))?;
    let mut archive =
        zip::ZipArchive::new(BufReader::new(file)).map_err(|e| install_error(format!("{} is not a zip that can be read: {e}", zip.display())))?;
    if archive.len() > MAX_ENTRIES {
        return Err(install_error(format!("the update zip holds {} entries, more than an update has", archive.len())));
    }
    let mut entries: Vec<(usize, PathBuf)> = Vec::new();
    for i in 0..archive.len() {
        let entry = archive.by_index(i).map_err(|e| install_error(format!("the update zip is damaged: {e}")))?;
        let name = entry.name().map_err(|e| install_error(format!("the update zip is damaged: {e}")))?;
        let Some(path) = entry.enclosed_name() else {
            return Err(install_error(format!("the update zip names a file outside its folder ({name:?})")));
        };
        if !name.split('/').filter(|part| !part.is_empty()).all(safe_name) {
            return Err(install_error(format!("the update zip names a file Windows can't hold as given ({name:?})")));
        }
        if entry.is_symlink() {
            return Err(install_error(format!("the update zip holds a link ({name:?})")));
        }
        if entry.is_dir() || path.components().count() == 0 {
            continue;
        }
        if !safe_relative(&path) {
            return Err(install_error(format!("the update zip names a file Windows can't hold as given ({:?})", entry.name())));
        }
        entries.push((i, path));
    }
    let top = single_top_folder(entries.iter().map(|(_, p)| p.as_path()));
    let files: Vec<(usize, PathBuf)> =
        entries.into_iter().map(|(i, p)| (i, top.as_ref().and_then(|t| p.strip_prefix(t).ok()).map(Path::to_path_buf).unwrap_or(p))).collect();
    if !files.iter().any(|(_, p)| is_program(p, exe_name)) {
        return Err(install_error(format!("the update zip has no {exe_name} at its top")));
    }
    if let Some((_, p)) = files.iter().find(|(_, p)| p.components().any(|c| updater_name(&c.as_os_str().to_string_lossy(), exe_name))) {
        return Err(install_error(format!("the update zip holds {} (a name the updater uses itself)", p.display())));
    }
    let mut seen = std::collections::HashSet::new();
    if let Some((_, p)) = files.iter().find(|(_, p)| !seen.insert(folded(&p.to_string_lossy()))) {
        return Err(install_error(format!("the update zip holds {} twice", p.display())));
    }
    let mut left = MAX_UNPACKED;
    for (i, rel) in &files {
        let mut entry = archive.by_index(*i).map_err(|e| install_error(format!("the update zip is damaged: {e}")))?;
        let out = stage.join(rel);
        if let Some(parent) = out.parent() {
            fs::create_dir_all(parent).map_err(|e| install_error(format!("could not create {}: {e}", parent.display())))?;
        }
        let mut file =
            File::options().write(true).create_new(true).open(&out).map_err(|e| install_error(format!("could not write {}: {e}", out.display())))?;
        let n = io::copy(&mut (&mut entry).take(left.saturating_add(1)), &mut file)
            .map_err(|e| install_error(format!("could not unpack {}: {e}", rel.display())))?;
        if n > left {
            return Err(install_error(format!("the update zip unpacks to more than {} MB", MAX_UNPACKED >> 20)));
        }
        left -= n;
        file.sync_all().map_err(|e| install_error(format!("could not write {}: {e}", out.display())))?;
    }
    let (program, mut rest): (Vec<_>, Vec<_>) = files.into_iter().map(|(_, p)| p).partition(|p| is_program(p, exe_name));
    rest.extend(program);
    Ok(rest)
}

fn single_top_folder<'a>(paths: impl Iterator<Item = &'a Path>) -> Option<PathBuf> {
    let mut top: Option<&std::ffi::OsStr> = None;
    let mut any = false;
    for p in paths {
        any = true;
        let mut parts = p.components();
        let (Some(Component::Normal(first)), Some(_)) = (parts.next(), parts.next()) else { return None };
        match top {
            None => top = Some(first),
            Some(t) if t == first => {}
            Some(_) => return None,
        }
    }
    if any { top.map(PathBuf::from) } else { None }
}

#[derive(Debug)]
struct Moved {
    target: PathBuf,
    old: Option<PathBuf>,
    placed: bool,
}

fn swap(stage: &Path, dir: &Path, files: &[PathBuf], moved: &mut Vec<Moved>) -> Result<(), UpdateError> {
    for rel in files {
        let target = dir.join(rel);
        let staged = stage.join(rel);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|e| install_error(format!("could not create {}: {e}", parent.display())))?;
        }
        if target.is_dir() {
            return Err(install_error(format!("{} is a folder; the update has a file there", target.display())));
        }
        let old = if target.exists() {
            let old = old_path(&target);
            if old.exists() {
                retry(|| fs::remove_file(&old)).map_err(|e| {
                    install_error(format!(
                        "{} from an earlier update can't be deleted ({e}); quit every copy of the app and try again",
                        old.display()
                    ))
                })?;
            }
            retry(|| fs::rename(&target, &old)).map_err(|e| install_error(format!("could not move {} aside: {e}", target.display())))?;
            clear_read_only(&old);
            Some(old)
        } else {
            None
        };
        moved.push(Moved { target: target.clone(), old, placed: false });
        retry(|| fs::rename(&staged, &target)).map_err(|e| install_error(format!("could not put the new {} in place: {e}", rel.display())))?;
        if let Some(m) = moved.last_mut() {
            m.placed = true;
        }
    }
    Ok(())
}

fn clear_read_only(file: &Path) {
    let Ok(meta) = fs::metadata(file) else { return };
    let mut perms = meta.permissions();
    if perms.readonly() {
        #[allow(clippy::permissions_set_readonly_false)]
        perms.set_readonly(false);
        if let Err(e) = fs::set_permissions(file, perms) {
            log::debug!("updates: {} stays read-only: {e}", file.display());
        }
    }
}

fn roll_back(moved: &[Moved]) -> Vec<String> {
    let mut problems = Vec::new();
    for m in moved.iter().rev() {
        if m.placed
            && let Err(e) = retry(|| fs::remove_file(&m.target))
        {
            problems.push(format!("{} could not be deleted ({e})", m.target.display()));
            continue;
        }
        if let Some(old) = &m.old
            && let Err(e) = retry(|| fs::rename(old, &m.target))
        {
            problems.push(format!("{} could not be renamed back to {} ({e})", old.display(), m.target.display()));
        }
    }
    problems
}

fn retry<T>(op: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    retry_for(RETRY_FOR, op)
}

fn retry_for<T>(wait: Duration, mut op: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    let start = Instant::now();
    loop {
        match op() {
            Ok(v) => return Ok(v),
            Err(e) if (e.kind() == io::ErrorKind::PermissionDenied || matches!(e.raw_os_error(), Some(32 | 33))) && start.elapsed() < wait => {
                std::thread::sleep(RETRY_PAUSE)
            }
            Err(e) => return Err(e),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Start {
    Go,
    AfterUpdate,
    Undone(PathBuf),
}

pub fn on_start(exe: &Path, after_update: bool, wait_for_old: &mut dyn FnMut(), start: &mut dyn FnMut(&Path) -> Result<(), String>) -> Start {
    begin(exe, after_update, false, wait_for_old, start)
}

pub fn on_start_again(exe: &Path, after_update: bool, wait_for_old: &mut dyn FnMut(), start: &mut dyn FnMut(&Path) -> Result<(), String>) -> Start {
    begin(exe, after_update, true, wait_for_old, start)
}

fn begin(exe: &Path, after_update: bool, again: bool, wait_for_old: &mut dyn FnMut(), start: &mut dyn FnMut(&Path) -> Result<(), String>) -> Start {
    let (Some(dir), Some(exe_name)) = (exe.parent(), exe.file_name().map(|n| n.to_string_lossy().to_string())) else { return Start::Go };
    let waited = after_update && old_path(exe).exists();
    if waited {
        wait_for_old();
    }
    let go = if waited { Start::AfterUpdate } else { Start::Go };
    let path = manifest_path(dir, &exe_name);
    let opened = if again { open_when_free(&path) } else { Held::open(&path) };
    let held = match opened {
        Ok(Some(h)) => h,
        Ok(None) => return go,
        Err(e) => {
            log::warn!("updates: could not open this copy's update manifest: {e}");
            return go;
        }
    };
    let Some((held, mut m)) = contents(held) else { return go };
    match m.state {
        State::Swapping => {
            log::warn!("updates: the update from {} to {} stopped half way; the previous version is put back", m.from, m.to);
            undo(dir, &exe_name, held, &mut m, start)
        }
        State::Swapped if again && m.attempts > 0 => {
            keep_running(held);
            go
        }
        State::Swapped if m.attempts > 0 => {
            log::warn!("updates: {} started before without coming up; the previous version, {}, is put back", m.to, m.from);
            undo(dir, &exe_name, held, &mut m, start)
        }
        State::Swapped => {
            m.attempts += 1;
            if let Err(e) = held.write(&m) {
                log::warn!("updates: could not count this start in the update manifest: {e}");
            }
            keep_running(held);
            go
        }
        State::Confirmed | State::Undone => go,
    }
}

fn open_when_free(path: &Path) -> io::Result<Option<Held>> {
    let since = Instant::now();
    loop {
        match Held::open(path)? {
            Some(h) => return Ok(Some(h)),
            None if !path.exists() || since.elapsed() >= LEFTOVER_WAIT => return Ok(None),
            None => std::thread::sleep(RETRY_PAUSE),
        }
    }
}

pub fn release_start(exe: &Path) {
    let (Some(dir), Some(exe_name)) = (exe.parent(), exe.file_name().map(|n| n.to_string_lossy().to_string())) else { return };
    let Some(held) = take_running(&manifest_path(dir, &exe_name)) else { return };
    let Some((held, mut m)) = contents(held) else { return };
    if m.state == State::Swapped && m.attempts > 0 {
        m.attempts -= 1;
        if let Err(e) = held.write(&m) {
            log::warn!("updates: could not take this start back in the update manifest: {e}");
        }
    }
}

fn undo(dir: &Path, exe_name: &str, held: Held, m: &mut Manifest, start: &mut dyn FnMut(&Path) -> Result<(), String>) -> Start {
    let program_swapped = m.files.iter().any(|f| is_program(f, exe_name) && (old_path(&dir.join(f)).exists() || m.added.contains(f)));
    let mut not_back = 0usize;
    for rel in &m.files {
        let target = dir.join(rel);
        let (old, failed) = (old_path(&target), failed_path(&target));
        if !old.exists() && !m.added.contains(rel) {
            continue;
        }
        if target.exists() {
            let _ = fs::remove_file(&failed);
            if let Err(e) = retry(|| fs::rename(&target, &failed)) {
                log::warn!("updates: could not move {} aside: {e}", target.display());
                not_back += usize::from(old.exists());
                continue;
            }
        }
        if old.exists()
            && let Err(e) = retry(|| fs::rename(&old, &target))
        {
            not_back += 1;
            log::warn!("updates: could not put {} back: {e}", target.display());
            if let Err(e) = retry(|| fs::rename(&failed, &target)) {
                log::warn!("updates: could not put the new {} back either ({e}); it is {}", target.display(), failed.display());
            }
        }
    }
    if not_back > 0 {
        m.state = State::Swapping;
        if let Err(e) = held.write(m) {
            log::warn!("updates: could not record the unfinished undo: {e}");
        }
        log::warn!(
            "updates: {not_back} file(s) of {} could not be put back; this copy keeps {} for now and tries again at its next start",
            m.from,
            m.to
        );
        return Start::Go;
    }
    m.state = State::Undone;
    if let Err(e) = held.write(m) {
        log::warn!("updates: could not record the undone update: {e}");
    }
    drop(held);
    let exe = dir.join(exe_name);
    if !program_swapped || !exe.is_file() {
        return Start::Go;
    }
    match start(&exe) {
        Ok(()) => Start::Undone(exe),
        Err(e) => {
            log::warn!("updates: the previous version could not be started ({e}); start it by hand");
            Start::Undone(exe)
        }
    }
}

pub fn confirm(exe: &Path) {
    let (Some(dir), Some(exe_name)) = (exe.parent(), exe.file_name().map(|n| n.to_string_lossy().to_string())) else { return };
    let path = manifest_path(dir, &exe_name);
    let held = match take_running(&path) {
        Some(h) => h,
        None => match Held::open(&path) {
            Ok(Some(h)) => h,
            _ => return,
        },
    };
    let Some((held, mut m)) = contents(held) else { return };
    if m.state != State::Swapped {
        return;
    }
    m.state = State::Confirmed;
    if let Err(e) = held.write(&m) {
        log::warn!("updates: could not confirm the update in its manifest: {e}");
        return;
    }
    log::info!("updates: {} is up; the files of {} are deleted", m.to, m.from);
    finish(dir, held, &m);
}

fn finish(dir: &Path, held: Held, m: &Manifest) {
    let leftover = |f: &Path| match m.state {
        State::Confirmed => old_path(f),
        _ => failed_path(f),
    };
    let mut left = 0usize;
    for rel in &m.files {
        let file = leftover(&dir.join(rel));
        match retry_for(LEFTOVER_WAIT, || fs::remove_file(&file)) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => {
                left += 1;
                log::debug!("updates: {} is still in use ({e}); deleted next time", file.display());
            }
        }
    }
    if m.state == State::Undone {
        log::warn!("updates: the update from {} to {} was undone; {} runs", m.from, m.to, m.from);
    }
    if left == 0 {
        held.remove();
    }
}

pub fn clean_up(dir: &Path, exe_name: &str) {
    let path = manifest_path(dir, exe_name);
    let tmp = with_suffix(&path, TMP_SUFFIX);
    match Held::open(&path) {
        Ok(Some(held)) => {
            let _ = fs::remove_file(&tmp);
            if let Some((held, m)) = contents(held)
                && matches!(m.state, State::Confirmed | State::Undone)
            {
                finish(dir, held, &m);
            }
        }
        Ok(None) if path.exists() => return,
        Ok(None) => {}
        Err(e) => {
            log::debug!("updates: could not open {}: {e}", path.display());
            return;
        }
    }
    let prefix = folded(&stage_prefix(exe_name));
    let ours = format!("{prefix}{}", std::process::id());
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let name = folded(&entry.file_name().to_string_lossy());
        let Ok(kind) = entry.file_type() else { continue };
        if !name.starts_with(&prefix) || name == ours {
            continue;
        }
        let gone = if kind.is_dir() { fs::remove_dir_all(entry.path()) } else { fs::remove_file(entry.path()) };
        if let Err(e) = gone {
            log::debug!("updates: could not delete {}: {e}", entry.path().display());
        }
    }
}

#[cfg(test)]
mod tests;
