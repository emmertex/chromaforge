//! "Sync this folder now" hand-offs (issue #123): `sync-folder [OPTIONS] FOLDER` and
//! `open-url [OPTIONS] URL`, the same as `run [OPTIONS] folder.synchronize path=FOLDER` (with
//! `--connect`, in the running app; else headless, on `--library DIR`). A URL is one of the
//! app's links (`<scheme>://sync?path=…`, see `lcc_engine::link`): only the commands a link may
//! name are run.

use serde_json::Value;

use crate::run_opts::PassThrough;

/// Split `args` into the `run` options and the rest.
fn split(args: &[String]) -> Result<(PassThrough, Vec<String>), String> {
    let mut run = PassThrough::default();
    let mut rest = Vec::new();
    let mut i = 0;
    while let Some(a) = args.get(i) {
        if !run.take(args, &mut i)? {
            // (another option goes to `run`, which says if it does not know it)
            if a.starts_with("--") { run.words.push(a.clone()) } else { rest.push(a.clone()) }
        }
        i += 1;
    }
    Ok((run, rest))
}

fn run_line(mut opts: Vec<String>, command: &str, params: &Value) -> Vec<String> {
    opts.push(command.to_string());
    opts.push(params.to_string());
    opts
}

/// `sync-folder [OPTIONS] FOLDER`: the `run` arguments.
pub fn sync_folder_args(args: &[String]) -> Result<Vec<String>, String> {
    let (run, rest) = split(args)?;
    let [folder] = rest.as_slice() else {
        return Err("sync-folder: give one folder of the library".into());
    };
    let folder = crate::targets::absolute_folder(folder).map_err(|e| format!("sync-folder: {e}"))?;
    run.need_somewhere_to_keep("sync-folder")?;
    Ok(run_line(run.words, "folder.synchronize", &serde_json::json!({"path": folder})))
}

/// `open-url [OPTIONS] URL`: the `run` arguments.
pub fn open_url_args(args: &[String]) -> Result<Vec<String>, String> {
    let (run, rest) = split(args)?;
    let [url] = rest.as_slice() else {
        return Err("open-url: give one link".into());
    };
    let link = lcc_engine::link::parse(url).map_err(|e| format!("open-url: {e}"))?;
    run.need_somewhere_to_keep("open-url")?;
    Ok(run_line(run.words, link.command, &link.params))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn builds_run_lines() {
        let r = sync_folder_args(&s(&["--connect", "18101", "/p/trip"])).unwrap();
        assert_eq!(&r[..3], &s(&["--connect", "18101", "folder.synchronize"])[..]);
        let p: Value = serde_json::from_str(&r[3]).unwrap();
        assert!(p["path"].as_str().unwrap().ends_with("trip"));
        let url = lcc_engine::link::sync_link("/p/a b");
        let r = open_url_args(&s(&["--library", "/l", &url])).unwrap();
        assert_eq!(&r[..3], &s(&["--library", "/l", "folder.synchronize"])[..]);
        let p: Value = serde_json::from_str(&r[3]).unwrap();
        assert_eq!(p["path"], "/p/a b");
    }

    #[test]
    fn bad_arguments_are_errors() {
        assert!(sync_folder_args(&s(&[])).is_err());
        assert!(sync_folder_args(&s(&["a", "b"])).is_err());
        assert!(sync_folder_args(&s(&["--library"])).is_err());
        assert!(open_url_args(&s(&["https://example.com"])).is_err());
        assert!(open_url_args(&s(&[])).is_err());
    }
}
