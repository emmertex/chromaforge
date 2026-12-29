//! User API keys: this machine only, never in the catalog, XMP, exports or logs.
//!
//! Source order: `<PREFIX>_GENFILL_<PROVIDER>_KEY` env var (e.g. `<PREFIX>_GENFILL_OPENAI_KEY`),
//! else `genfill-keys.json` in the app settings folder (engine passes the path and the writer: atomic,
//! private from its creation, a link written through). A change to the file is made under a lock on
//! `genfill-keys.lock`, so two saves can't lose one another's key. Windows relies on the user-profile
//! (`%APPDATA%`) ACLs — Credential Manager would need a native call, kept out of everything but
//! `crates/sysmem` (proposed follow-up).
//!
//! A key that is set up but unusable (an environment value that is no key, a damaged file) is a
//! [`KeyProblem`], never a fall back to another key or to "no key": the other key may bill another account.
//!
//! Nothing returns a key to display callers: [`KeyStore::status`] gives where it is set, [`KeyStore::hint`]
//! the last four characters.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::Provider;

/// Where a provider's key comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeySource {
    None,
    /// Settings file.
    Settings,
    /// Environment variable.
    Env,
}

impl KeySource {
    pub fn id(self) -> &'static str {
        match self {
            KeySource::None => "none",
            KeySource::Settings => "settings",
            KeySource::Env => "env",
        }
    }
}

/// How the keys file gets to disk: atomically, private (0600 on Unix) from the moment it exists, writing
/// through a link, leaving nothing behind on failure.
pub type Writer = fn(&Path, &[u8]) -> std::io::Result<()>;

/// The keys file (`Default`: env vars only).
#[derive(Clone, Debug, Default)]
pub struct KeyStore {
    file: Option<(PathBuf, Writer)>,
}

/// Largest keys file read or written.
const MAX_FILE: u64 = 64 * 1024;

/// How long a save waits for another one to finish.
const LOCK_WAIT: Duration = Duration::from_secs(5);

/// Why a key that is set up cannot be used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeyProblem {
    /// The environment variable is set to something that is no API key.
    Env { var: String },
    /// The key saved in the file is no API key.
    Saved,
    /// The keys file is there but cannot be read.
    File { path: PathBuf, why: String },
}

impl std::fmt::Display for KeyProblem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            KeyProblem::Env { var } => write!(f, "{var} is set, but not to an API key (no spaces, 8 to 512 characters): correct or unset it"),
            KeyProblem::Saved => write!(f, "the saved API key is damaged: enter it again in Settings → Generative Fill"),
            KeyProblem::File { path, why } => write!(f, "the keys file {} can't be read ({why}): fix or delete it", path.display()),
        }
    }
}

impl std::error::Error for KeyProblem {}

/// Env var for `p`'s key.
pub fn env_var(p: Provider) -> String {
    lcc_brand::env_var(&env_name(p))
}

/// [`env_var`] without the app prefix (what [`lcc_brand::env_os`] takes).
fn env_name(p: Provider) -> String {
    format!("GENFILL_{}_KEY", p.info().id.to_ascii_uppercase())
}

/// Whether `key` looks like an API key (printable ASCII, no spaces, 8…512 chars).
pub fn plausible(key: &str) -> bool {
    (8..=512).contains(&key.len()) && key.chars().all(|c| c.is_ascii_graphic())
}

/// What the environment's value for a key means: unset (or blank), a key, or no key.
fn from_env(value: Option<&std::ffi::OsStr>, var: impl FnOnce() -> String) -> Result<Option<String>, KeyProblem> {
    let Some(value) = value else { return Ok(None) };
    match value.to_str().map(str::trim) {
        Some("") => Ok(None),
        Some(k) if plausible(k) => Ok(Some(k.to_string())),
        _ => Err(KeyProblem::Env { var: var() }),
    }
}

impl KeyStore {
    pub fn new(path: Option<PathBuf>, write: Writer) -> KeyStore {
        KeyStore { file: path.map(|p| (p, write)) }
    }

    pub fn path(&self) -> Option<&Path> {
        self.file.as_ref().map(|(p, _)| p.as_path())
    }

    /// The saved keys; no file holds none.
    fn read(&self) -> Result<BTreeMap<String, String>, KeyProblem> {
        let Some(path) = self.path() else { return Ok(BTreeMap::new()) };
        let damaged = |why: String| KeyProblem::File { path: path.to_path_buf(), why };
        let bytes = match lcc_readcap::read(path, MAX_FILE) {
            Ok(b) => b,
            Err(lcc_readcap::ReadError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {
                // a link whose file is away (a volume not mounted) is a keys file that can't be read, not none
                return match std::fs::symlink_metadata(path) {
                    Ok(_) => Err(damaged("a link to a file that isn't there".into())),
                    Err(_) => Ok(BTreeMap::new()),
                };
            }
            Err(e) => return Err(damaged(e.to_string())),
        };
        // (the parser's own message can quote the file, keys included: only the place is given)
        serde_json::from_slice(&bytes).map_err(|e| damaged(format!("not the JSON the app writes, line {} column {}", e.line(), e.column())))
    }

    /// `p`'s key and where it came from; `None` when none is set up.
    pub fn get(&self, p: Provider) -> Result<Option<(String, KeySource)>, KeyProblem> {
        if p.is_local() {
            return Ok(None);
        }
        self.get_with(p, lcc_brand::env_os_named(&env_name(p)))
    }

    /// [`KeyStore::get`] for the environment's variable and value.
    fn get_with(&self, p: Provider, env: Option<(String, std::ffi::OsString)>) -> Result<Option<(String, KeySource)>, KeyProblem> {
        let (var, value) = env.map_or((None, None), |(var, value)| (Some(var), Some(value)));
        if let Some(k) = from_env(value.as_deref(), || var.unwrap_or_else(|| env_var(p)))? {
            return Ok(Some((k, KeySource::Env)));
        }
        match self.read()?.get(p.info().id).map(|k| k.trim()) {
            None => Ok(None),
            Some(k) if plausible(k) => Ok(Some((k.to_string(), KeySource::Settings))),
            Some(_) => Err(KeyProblem::Saved),
        }
    }

    /// Where `p`'s key is set up, usable or not ([`KeyStore::get`] says which): a broken key still belongs to this
    /// service, so nothing moves on to another one. A file that can't be read counts for every service.
    pub fn status(&self, p: Provider) -> KeySource {
        match self.get(p) {
            Ok(Some((_, s))) => s,
            Ok(None) => KeySource::None,
            Err(KeyProblem::Env { .. }) => KeySource::Env,
            Err(KeyProblem::Saved | KeyProblem::File { .. }) => KeySource::Settings,
        }
    }

    /// Key's last four chars (`abcd`), to tell keys apart in Settings. Plain ASCII: an ellipsis
    /// mojibakes ("â€¦") wherever text is read as Latin-1.
    pub fn hint(&self, p: Provider) -> Option<String> {
        let (k, _) = self.get(p).ok()??;
        Some(k.chars().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect())
    }

    /// Store (`Some`) or forget (`None`) `p`'s key in the settings file. A file that can't be read is left as it is.
    pub fn set(&self, p: Provider, key: Option<&str>) -> Result<(), String> {
        let (path, write) = self.file.as_ref().ok_or("there is no settings folder to keep the key in; set the environment variable instead")?;
        let key = key.map(str::trim);
        if key.is_some_and(|k| !plausible(k)) {
            return Err("that does not look like an API key (no spaces, 8 to 512 characters)".into());
        }
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("could not create the settings folder: {e}"))?;
        }
        // held until the new file is in place
        let _lock = lock(&path.with_extension("lock"))?;
        let mut all = self.read().map_err(|e| format!("{e}; it was left as it is"))?;
        match key {
            Some(k) => {
                all.insert(p.info().id.to_string(), k.to_string());
            }
            None => {
                all.remove(p.info().id);
            }
        }
        let body = serde_json::to_vec_pretty(&all).map_err(|e| e.to_string())?;
        if body.len() as u64 > MAX_FILE {
            return Err(format!("the keys file {} would be too large: remove the entries the app did not write", path.display()));
        }
        write(path, &body).map_err(|e| format!("could not save the key: {e}"))
    }
}

/// The lock a change to the keys file is made under, released when the file handle drops.
fn lock(path: &Path) -> Result<std::fs::File, String> {
    let mut open = std::fs::OpenOptions::new();
    open.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut open, 0o600);
    let failed = |e: std::io::Error| format!("could not lock the keys file: {e}");
    let file = open.open(path).map_err(failed)?;
    let until = Instant::now() + LOCK_WAIT;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(std::fs::TryLockError::WouldBlock) if Instant::now() < until => std::thread::sleep(Duration::from_millis(25)),
            Err(std::fs::TryLockError::WouldBlock) => return Err("another copy of the app is saving a key: try again".into()),
            // a volume or system that can't lock (as the library's own lock takes it): the save itself is still whole
            Err(std::fs::TryLockError::Error(e)) => {
                log::warn!("generative fill: saving the keys without a lock ({e})");
                return Ok(file);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (the app's writer is the engine's; this one is enough to test the store)
    fn write(path: &Path, body: &[u8]) -> std::io::Result<()> {
        std::fs::write(path, body)
    }

    fn store(dir: &Path) -> KeyStore {
        KeyStore::new(Some(dir.join("genfill-keys.json")), write)
    }

    fn settings(key: &str) -> Result<Option<(String, KeySource)>, KeyProblem> {
        Ok(Some((key.to_string(), KeySource::Settings)))
    }

    #[test]
    fn keys_are_stored_forgotten_and_never_shown() {
        let dir = lcc_testkit::TempDir::new("lc-genfill-keys");
        let store = store(&dir);
        assert_eq!(store.status(Provider::Bfl), KeySource::None);
        store.set(Provider::Bfl, Some("  bfl-test-key-1234 ")).unwrap();
        assert_eq!(store.get(Provider::Bfl), settings("bfl-test-key-1234"));
        assert_eq!(store.hint(Provider::Bfl).as_deref(), Some("1234"));
        assert!(store.set(Provider::Bfl, Some("has space inside")).is_err());
        store.set(Provider::Bfl, None).unwrap();
        assert_eq!(store.status(Provider::Bfl), KeySource::None);
        assert_eq!(store.get(Provider::Local), Ok(None));
        assert!(KeyStore::new(None, write).set(Provider::Bfl, Some("abcdefgh123")).is_err());
    }

    #[test]
    fn a_file_that_cannot_be_read_is_reported_and_never_written_over() {
        let dir = lcc_testkit::TempDir::new("lc-genfill-keys-damaged");
        let store = store(&dir);
        let file = dir.join("genfill-keys.json");
        // a parse error must not quote the file
        for damaged in [&b"{not json"[..], b"\"sk-secret-key-0001\"", br#"{"openai": 5}"#, b""] {
            std::fs::write(&file, damaged).unwrap();
            let problem = store.get(Provider::Bfl).unwrap_err();
            assert!(matches!(problem, KeyProblem::File { .. }), "{problem:?}");
            assert!(!problem.to_string().contains("sk-secret"), "{problem}");
            assert_eq!(store.status(Provider::Bfl), KeySource::Settings, "not moved on from");
            assert_eq!(store.hint(Provider::Bfl), None);
            for change in [Some("bfl-test-key-1234"), None] {
                let e = store.set(Provider::Bfl, change).unwrap_err();
                assert!(e.contains("genfill-keys.json") && e.contains("left as it is"), "{e}");
                assert_eq!(std::fs::read(&file).unwrap(), damaged);
            }
        }
    }

    #[test]
    fn a_saved_value_that_is_no_key_is_damaged_not_missing() {
        let dir = lcc_testkit::TempDir::new("lc-genfill-keys-saved");
        let store = store(&dir);
        std::fs::write(dir.join("genfill-keys.json"), br#"{"openai": "short", "bfl": "bfl-test-key-1234"}"#).unwrap();
        assert_eq!(store.get(Provider::OpenAi), Err(KeyProblem::Saved));
        assert_eq!(store.status(Provider::OpenAi), KeySource::Settings);
        assert_eq!(store.get(Provider::Bfl), settings("bfl-test-key-1234"));
        assert_eq!(store.get(Provider::Fal), Ok(None));
        // saving it again repairs it and keeps the others
        store.set(Provider::OpenAi, Some("sk-test-key-9999")).unwrap();
        assert_eq!(store.get(Provider::OpenAi), settings("sk-test-key-9999"));
        assert_eq!(store.get(Provider::Bfl), settings("bfl-test-key-1234"));
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_a_file_that_is_away_is_a_problem_not_no_keys() {
        let dir = lcc_testkit::TempDir::new("lc-genfill-keys-link");
        let store = store(&dir);
        std::os::unix::fs::symlink(dir.join("away/keys.json"), dir.join("genfill-keys.json")).unwrap();
        assert!(matches!(store.get(Provider::OpenAi), Err(KeyProblem::File { .. })));
        assert!(store.set(Provider::OpenAi, Some("sk-test-key-9999")).is_err());
    }

    #[test]
    fn an_environment_value_is_a_key_a_problem_or_unset() {
        let at = |v: Option<&str>| from_env(v.map(std::ffi::OsStr::new), || "X_KEY".into());
        assert_eq!(at(None), Ok(None));
        assert_eq!(at(Some("")), Ok(None));
        assert_eq!(at(Some("   ")), Ok(None));
        assert_eq!(at(Some(" abcd1234 ")), Ok(Some("abcd1234".into())));
        for bad in ["abcd123", "has space inside", "ключ-ключ-ключ", &"k".repeat(513)] {
            assert_eq!(at(Some(bad)), Err(KeyProblem::Env { var: "X_KEY".into() }), "{bad}");
        }
        assert_eq!(at(Some(&"k".repeat(512))), Ok(Some("k".repeat(512))));
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            let v = std::ffi::OsStr::from_bytes(b"abcd1234\xff");
            assert!(from_env(Some(v), || "X_KEY".into()).is_err());
        }
    }

    #[test]
    fn a_bad_environment_value_is_never_passed_over_for_the_saved_key() {
        let dir = lcc_testkit::TempDir::new("lc-genfill-keys-precedence");
        let store = store(&dir);
        store.set(Provider::Bfl, Some("bfl-saved-key-0000")).unwrap();
        let env = |v: &str| Some(("OLD_GENFILL_BFL_KEY".to_string(), std::ffi::OsString::from(v)));
        // the variable that holds it is the one named
        assert_eq!(store.get_with(Provider::Bfl, env("no key")), Err(KeyProblem::Env { var: "OLD_GENFILL_BFL_KEY".into() }));
        assert_eq!(store.get_with(Provider::Bfl, env("bfl-env-key-1111")), Ok(Some(("bfl-env-key-1111".into(), KeySource::Env))));
        assert_eq!(store.get_with(Provider::Bfl, env("  ")), settings("bfl-saved-key-0000"));
        assert_eq!(store.get_with(Provider::Bfl, None), settings("bfl-saved-key-0000"));
    }

    #[test]
    fn redaction_hides_the_key() {
        let k = "sk-proj-abcdefghijklmnop";
        assert_eq!(super::super::redact(&format!("bad key {k} given"), k), "bad key ••• given");
        assert_eq!(super::super::redact("Incorrect API key provided: sk-proj-abcd****mnop", k), "Incorrect API key provided: •••****mnop");
        assert_eq!(super::super::redact("short", "abc"), "short");
    }

    #[test]
    fn a_key_file_is_read_to_its_size_limit_and_not_past_it() {
        let dir = lcc_testkit::TempDir::new("lc-genfill-keys-size");
        let file = dir.join("genfill-keys.json");
        let store = store(&dir);
        store.set(Provider::Bfl, Some("bfl-test-key-1234")).unwrap();
        let mut bytes = std::fs::read(&file).unwrap();
        let pad = |bytes: &mut Vec<u8>, to: u64| bytes.resize(usize::try_from(to).unwrap(), b' ');
        pad(&mut bytes, MAX_FILE - 1);
        std::fs::write(&file, &bytes).unwrap();
        assert_eq!(store.status(Provider::Bfl), KeySource::Settings, "one under the limit");
        pad(&mut bytes, MAX_FILE);
        std::fs::write(&file, &bytes).unwrap();
        assert!(store.get(Provider::Bfl).is_ok(), "at the limit");
        pad(&mut bytes, MAX_FILE + 1);
        std::fs::write(&file, &bytes).unwrap();
        assert!(matches!(store.get(Provider::Bfl), Err(KeyProblem::File { .. })), "one over the limit");
    }

    #[test]
    fn a_held_lock_refuses_a_save_and_a_released_one_lets_it_through() {
        let dir = lcc_testkit::TempDir::new("lc-genfill-keys-lock");
        let store = store(&dir);
        let held = lock(&dir.join("genfill-keys.lock")).unwrap();
        let other = store.clone();
        let saving = std::thread::spawn(move || other.set(Provider::Bfl, Some("bfl-test-key-1234")));
        std::thread::sleep(Duration::from_millis(100));
        assert!(!saving.is_finished(), "waits for the lock");
        drop(held);
        saving.join().unwrap().unwrap();
        assert_eq!(store.get(Provider::Bfl), settings("bfl-test-key-1234"));
    }

    #[test]
    fn saves_at_the_same_time_keep_every_key() {
        let dir = lcc_testkit::TempDir::new("lc-genfill-keys-both");
        let store = store(&dir);
        for round in 0..20 {
            let _ = std::fs::remove_file(dir.join("genfill-keys.json"));
            std::thread::scope(|s| {
                for p in super::super::SERVICES {
                    let store = &store;
                    s.spawn(move || store.set(p, Some("test-key-0000-abcd")).unwrap());
                }
            });
            for p in super::super::SERVICES {
                assert_eq!(store.status(p), KeySource::Settings, "round {round} {p:?}");
            }
        }
    }

    #[test]
    fn a_fifo_in_place_of_the_key_file_is_a_problem_and_is_not_opened() {
        let dir = lcc_testkit::TempDir::new("lc-genfill-keys-fifo");
        let file = dir.join("genfill-keys.json");
        if !lcc_testkit::make_fifo(&file) {
            lcc_testkit::skip!(System, "mkfifo is not available");
            return;
        }
        let got = lcc_testkit::within(10, move || KeyStore::new(Some(file), write).get(Provider::Bfl)).expect("a FIFO must not be opened");
        assert!(matches!(got, Err(KeyProblem::File { .. })), "{got:?}");
    }
}
