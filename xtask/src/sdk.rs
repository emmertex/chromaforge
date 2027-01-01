//! The tests under `sdk/`: the plug-in SDK, the example plug-ins and the stamp tool are each their own
//! workspace (`sdk` is excluded from the root one), so `cargo test --workspace` never reaches them.

use std::path::{Path, PathBuf};

/// The directory whose workspaces are tested: a change under it makes `ci --quick` run [`test`].
pub const DIR: &str = "sdk/";

/// Every `Cargo.toml` under `sdk/`, in order.
fn manifests(root: &Path) -> Result<Vec<PathBuf>, String> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
        for entry in std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))? {
            let path = entry.map_err(|e| format!("{}: {e}", dir.display()))?.path();
            if path.is_dir() {
                if path.file_name().is_some_and(|n| n != "target" && n != "src") {
                    walk(&path, out)?;
                }
            } else if path.file_name().is_some_and(|n| n == "Cargo.toml") {
                out.push(path);
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(&root.join(DIR), &mut out)?;
    out.sort();
    if out.is_empty() {
        return Err(format!("no Cargo.toml under {DIR}: nothing of the SDK would be tested"));
    }
    Ok(out)
}

/// `cargo test` in each of them, sharing one target directory below the workspace's.
pub fn test(root: &Path) -> Result<(), String> {
    let meta = crate::metadata()?;
    let target = meta["target_directory"].as_str().map(PathBuf::from).ok_or("cargo metadata: no target_directory")?.join("sdk");
    for manifest in manifests(root)? {
        let mut c = crate::cargo();
        c.args(["test", "--locked", "--manifest-path"]).arg(&manifest).arg("--target-dir").arg(&target);
        let shown = manifest.strip_prefix(root).unwrap_or(&manifest);
        crate::run(c, &format!("cargo test --locked --manifest-path {}", shown.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sdk_every_example_and_the_stamp_tool_are_tested() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().expect("xtask is in the workspace");
        let found: Vec<String> =
            manifests(root).expect("sdk/ is there").iter().map(|m| m.strip_prefix(root).unwrap_or(m).to_string_lossy().replace('\\', "/")).collect();
        for want in ["sdk/plugin/Cargo.toml", "sdk/stamp/Cargo.toml", "sdk/examples/catalog-tools/Cargo.toml"] {
            assert!(found.iter().any(|f| f == want), "{want} is not among {found:?}");
        }
        for example in std::fs::read_dir(root.join("sdk/examples")).expect("examples").flatten().filter(|e| e.path().is_dir()) {
            let want = format!("sdk/examples/{}/Cargo.toml", example.file_name().to_string_lossy());
            assert!(!example.path().join("Cargo.toml").is_file() || found.contains(&want), "{want} is not among {found:?}");
        }
    }
}
