//! The the app plugin for Logi Options+ (MX Creative Console): finding it, installing it
//! through Logi's own installer and removing it again (Settings ▸ Controls).
//!
//! The plugin's source is in `packaging/logi` (C#, the Logi Actions SDK); its
//! `scripts/package.ps1` builds `the app.lplug4`. A the app release carries that file next to its executable
//! (`the app.lplug4` or `plugins/the app.lplug4`); `<PREFIX>_LOGI_PLUGIN` points at another
//! copy. Installing hands it to `LogiPluginServiceTool install-plugin` — what double-clicking a
//! `.lplug4` does — so Logi Options+ asks the user to confirm, installs the plugin and its default
//! profiles and reloads its plugin service by itself. Nothing else of Options+ is touched.
//!
//! Windows only for now: elsewhere there is no installer and Settings ▸ Controls says how to
//! install the plugin by hand.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use lcc_ui_egui::surface_plugin::{PluginInstaller, PluginStatus};

/// The largest of the plugin's small text files read (its package description and its connection settings).
const MAX_SMALL_FILE: u64 = 64 << 10;

/// The installer for this platform, if it has one.
pub fn installer() -> Option<Arc<dyn PluginInstaller>> {
    if cfg!(windows) { Some(Arc::new(Logi)) } else { None }
}

struct Logi;

/// The plugin package's file name: `<app>.lplug4`.
fn package_name() -> String {
    format!("{}.lplug4", lcc_brand::DISPLAY_NAME)
}

fn env_dir(name: &str) -> Option<PathBuf> {
    std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// Logi's plugin installer (`LogiPluginServiceTool.exe`).
fn tool() -> Option<PathBuf> {
    let p = env_dir("ProgramFiles")?.join("Logi").join("LogiPluginService").join("LogiPluginServiceTool.exe");
    p.is_file().then_some(p)
}

/// `%LOCALAPPDATA%\Logi\LogiPluginService`.
fn service_dir() -> Option<PathBuf> {
    Some(env_dir("LOCALAPPDATA")?.join("Logi").join("LogiPluginService"))
}

/// `%LOCALAPPDATA%\Logi\LogiPluginService\PluginData\the app`: the plugin's own data folder
/// (its `config.json` and its trust token, `token.txt`).
fn data_dir() -> Option<PathBuf> {
    Some(service_dir()?.join("PluginData").join(lcc_brand::DISPLAY_NAME))
}

/// A plugin `config.json` naming `port`, made from the one that is there (`current`): the plugin reads other settings
/// from the same file, which the user put there.
fn config_with_port(current: Option<&str>, port: u16) -> String {
    let mut config = current.and_then(|t| serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(t).ok()).unwrap_or_default();
    config.insert("port".into(), port.into());
    format!("{}\n", serde_json::Value::Object(config))
}

/// The port in a plugin `config.json`.
fn config_port(text: &str) -> Option<u16> {
    serde_json::from_str::<serde_json::Value>(text).ok()?.get("port")?.as_u64().and_then(|p| u16::try_from(p).ok())
}

/// The plugin package that comes with this the app.
fn package() -> Option<PathBuf> {
    if let Some(p) = env_dir(&lcc_brand::env_var("LOGI_PLUGIN")).filter(|p| p.is_file()) {
        return Some(p);
    }
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    [dir.join(package_name()), dir.join("plugins").join(package_name())].into_iter().find(|p| p.is_file())
}

/// `version:` from a `LoupedeckPackage.yaml`.
fn yaml_version(text: &str) -> Option<String> {
    text.lines().find_map(|l| {
        let v = l.trim().strip_prefix("version:")?.trim().trim_matches(['\'', '"']);
        (!v.is_empty() && v.len() < 40).then(|| v.to_string())
    })
}

fn package_version(path: &Path) -> Option<String> {
    let bytes = lcc_readcap::read(path, lcc_surface::zip::MAX_ARCHIVE as u64).ok()?;
    let yaml = lcc_surface::zip::read_member(&bytes, "metadata/LoupedeckPackage.yaml").ok()?;
    yaml_version(&String::from_utf8_lossy(&yaml))
}

fn run_tool(verb: &str, pkg: &Path) -> Result<(), String> {
    let tool = tool().ok_or("Logi Options+ isn't installed on this computer")?;
    let mut c = std::process::Command::new(tool);
    c.arg(verb).arg(pkg);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        c.creation_flags(CREATE_NO_WINDOW);
    }
    let status = c.status().map_err(|e| format!("can't start Logi's installer: {e}"))?;
    if status.success() { Ok(()) } else { Err(format!("Logi's installer stopped with {status}")) }
}

impl PluginInstaller for Logi {
    fn name(&self) -> String {
        lcc_brand::fill("{app} plugin for Logi Options+")
    }

    fn status(&self) -> PluginStatus {
        let installed = service_dir()
            .map(|d| d.join("Plugins").join(lcc_brand::DISPLAY_NAME).join("metadata").join("LoupedeckPackage.yaml"))
            .and_then(|p| lcc_readcap::read_text(&p, MAX_SMALL_FILE, lcc_readcap::Follow::Links).ok())
            .map(|t| yaml_version(&t).unwrap_or_else(|| "?".into()));
        let pkg = package();
        PluginStatus {
            host: tool().map(|_| "Logi Options+".to_string()),
            installed,
            package: pkg.as_deref().and_then(package_version),
            package_path: pkg.map(|p| p.display().to_string()),
        }
    }

    fn install(&self, port: u16) -> Result<String, String> {
        let pkg = package().ok_or_else(|| lcc_brand::fill("this {app} has no plugin package with it"))?;
        // where the plugin finds the app (it reads this before every connection attempt)
        self.provision(None, port)?;
        run_tool("install-plugin", &pkg)?;
        Ok("Logi Options+ asks to install the plugin: click Continue there. The console then works by itself.".into())
    }

    fn plugin_token(&self) -> Option<String> {
        let path = data_dir()?.join("token.txt");
        // a token is 64 hex digits; anything big isn't one
        lcc_readcap::read_text(&path, 1024, lcc_readcap::Follow::Links).ok().map(|t| t.trim().to_string()).filter(|t| !t.is_empty())
    }

    fn provision(&self, token: Option<&str>, port: u16) -> Result<(), String> {
        let dir = data_dir().ok_or("no %LOCALAPPDATA%")?;
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        if let Some(t) = token {
            let path = dir.join("token.txt");
            std::fs::write(&path, t).map_err(|e| format!("{}: {e}", path.display()))?;
        }
        let config = dir.join("config.json");
        let current = lcc_readcap::read_text(&config, MAX_SMALL_FILE, lcc_readcap::Follow::Links).ok();
        if current.as_deref().and_then(config_port) != Some(port) {
            std::fs::write(&config, config_with_port(current.as_deref(), port)).map_err(|e| format!("{}: {e}", config.display()))?;
        }
        Ok(())
    }

    fn uninstall(&self) -> Result<String, String> {
        let pkg = package().ok_or_else(|| lcc_brand::fill("this {app} has no plugin package with it; remove the plugin in Logi Options+"))?;
        run_tool("uninstall-plugin", &pkg)?;
        Ok("Logi Options+ asks to remove the plugin: confirm it there.".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_port_keeps_what_else_the_config_says() {
        let old = r#"{"port": 7980, "blankTitle": "-", "textContrast": "outline"}"#;
        let new: serde_json::Value = serde_json::from_str(&config_with_port(Some(old), 7999)).unwrap();
        assert_eq!((new["port"].as_u64(), new["blankTitle"].as_str(), new["textContrast"].as_str()), (Some(7999), Some("-"), Some("outline")));
        // nothing there, or not an object: just the port
        for current in [None, Some("junk"), Some("[1, 2]"), Some("7")] {
            let v: serde_json::Value = serde_json::from_str(&config_with_port(current, 7999)).unwrap();
            assert_eq!(v, serde_json::json!({"port": 7999}), "{current:?}");
        }
    }

    /// The C# plugin (not built here) repeats the app's limits and matches one of its messages.
    #[test]
    fn the_plugin_keeps_to_the_apps_limits_and_messages() {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging/logi/src");
        let client = std::fs::read_dir(&src).unwrap().flatten().map(|d| d.path()).find(|p| p.to_string_lossy().ends_with(".Surface.Client")).unwrap();
        // the text between `before` and `after` in one of the client's files
        let quoted = |file: &str, before: &str, after: char| {
            let text = std::fs::read_to_string(client.join(file)).unwrap();
            text.split_once(before).and_then(|(_, rest)| rest.split_once(after)).map(|(v, _)| v.to_string()).unwrap()
        };
        let batch: usize = quoted("InputQueue.cs", "const int MaxBatch = ", ';').parse().unwrap();
        assert!(batch <= lcc_ui_egui::surface::MAX_EVENTS, "{batch}");
        let watch: usize = quoted("SurfaceClient.cs", ".OrderBy(x => x, StringComparer.Ordinal).Take(", ')').parse().unwrap();
        assert!(watch <= lcc_ui_egui::surface::MAX_WATCH, "{watch}");
        let hidden = quoted("SurfaceClient.cs", "error.Contains(\"", '"');
        assert!(crate::control_server::HIDDEN_WINDOW_ERROR.contains(&hidden), "{hidden}");
    }

    #[test]
    fn package_versions_read_from_the_yaml() {
        assert_eq!(yaml_version("type: plugin4\nname: Plugin\nversion: 0.2.0\n"), Some("0.2.0".into()));
        assert_eq!(yaml_version("version: '1.0'"), Some("1.0".into()));
        assert_eq!(yaml_version("name: x"), None);
        assert_eq!(yaml_version("version:"), None);
        assert_eq!(config_port("{\"port\": 7981}"), Some(7981));
        assert_eq!(config_port("{\"port\": 70000}"), None);
        assert_eq!(config_port("junk"), None);
        // a file that isn't a package has no version (and doesn't crash)
        let dir = std::env::temp_dir().join(format!("lc-logi-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("bad.lplug4");
        std::fs::write(&f, b"not a zip").unwrap();
        assert_eq!(package_version(&f), None);
        std::fs::remove_dir_all(&dir).ok();
    }
}
