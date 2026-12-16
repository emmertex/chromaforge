//! `restore`: put a library back as a backup holds it (fork-owned; the commands are `catalog.backups`, `catalog.restore` and
//! `catalog.restoreUndo`, run through `run`, and a restore that stopped is finished or rolled back here, before the library is
//! opened: opening it is refused until then).

use serde_json::{Map, Value, json};

const USAGE: &str = "restore [--library DIR] [--list] [--backup PATH] [--caches auto|setAside|keep] [--confirm] [--expect DIGEST] [--undo [--stamp S]] [--finish|--rollback]";

/// What `restore` was asked.
enum Ask {
    /// Run a command with these `run` arguments.
    Run(Vec<String>),
    /// Carry on (`true`) or put back (`false`) a restore that stopped in the library at this folder.
    Recover { library: String, finish: bool, open: bool },
}

fn parse(args: &[String]) -> Result<Ask, String> {
    let mut opts: Vec<String> = Vec::new();
    let mut params = Map::new();
    let (mut list, mut undo, mut finish, mut rollback, mut no_open) = (false, false, false, false, false);
    let mut library: Option<String> = None;
    let mut i = 0;
    while let Some(a) = args.get(i) {
        let value = |i: &mut usize| -> Result<String, String> {
            *i += 1;
            args.get(*i).cloned().ok_or_else(|| format!("{a} needs a value"))
        };
        match a.as_str() {
            "--library" => {
                let v = value(&mut i)?;
                opts.push(a.clone());
                opts.push(v.clone());
                library = Some(v);
            }
            "--connect" => {
                let bare =
                    args.get(i + 1).is_some_and(|n| !n.is_empty() && !n.contains('=') && (n.contains(':') || n.chars().all(|c| c.is_ascii_digit())));
                opts.push(a.clone());
                if bare {
                    opts.push(value(&mut i)?);
                }
            }
            "--list" => list = true,
            "--undo" => undo = true,
            "--finish" => finish = true,
            "--rollback" => rollback = true,
            "--no-open" => no_open = true,
            "--confirm" => {
                params.insert("confirm".into(), json!(true));
            }
            "--backup" => {
                params.insert("backup".into(), json!(value(&mut i)?));
            }
            "--expect" => {
                params.insert("expect".into(), json!(value(&mut i)?));
            }
            "--stamp" => {
                params.insert("stamp".into(), json!(value(&mut i)?));
            }
            "--caches" => {
                let v = value(&mut i)?;
                if !matches!(v.as_str(), "auto" | "setAside" | "keep") {
                    return Err(format!("--caches is auto, setAside or keep, not {v:?}"));
                }
                params.insert("caches".into(), json!(v));
            }
            other => return Err(format!("unexpected `{other}`\n{USAGE}")),
        }
        i += 1;
    }
    if usize::from(list) + usize::from(undo) + usize::from(finish) + usize::from(rollback) > 1 {
        return Err(format!("--list, --undo, --finish and --rollback are one thing each\n{USAGE}"));
    }
    if finish || rollback {
        let library = library.ok_or("--finish and --rollback need --library DIR: the folder of the library whose restore did not finish")?;
        return Ok(Ask::Recover { library, finish, open: !no_open });
    }
    let id = if list {
        "catalog.backups"
    } else if undo {
        "catalog.restoreUndo"
    } else {
        "catalog.restore"
    };
    opts.push(id.into());
    opts.push(Value::Object(params).to_string());
    Ok(Ask::Run(opts))
}

/// Run `restore` with these arguments.
pub fn run(args: &[String]) -> Result<(), String> {
    match parse(args)? {
        Ask::Run(run_args) => super::run(&run_args),
        Ask::Recover { library, finish, open } => {
            let dir = std::path::Path::new(&library);
            let done = if finish { lcc_engine::restore_session::finish_restore(dir) } else { lcc_engine::restore_session::roll_back_restore(dir) }
                .map_err(|e| super::library_error(&library, e))?;
            let what = if finish { "finished" } else { "rolled back" };
            eprintln!(
                "{}: the restore {} {what} ({} paths{})",
                super::CLI,
                done.stamp,
                done.targets,
                if done.already { ", already done" } else { "" }
            );
            if open {
                let mut session = lcc_engine::Session::new();
                session.open_library(dir, false).map_err(|e| super::library_error(&library, e))?;
                session.close_library().map_err(|e| super::library_error(&library, e))?;
                eprintln!("{}: the library opens", super::CLI);
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(s: &[&str]) -> Vec<String> {
        s.iter().map(|w| (*w).to_string()).collect()
    }

    #[test]
    fn a_restore_without_confirm_asks_for_the_plan_and_with_it_for_the_restore() {
        let Ok(Ask::Run(a)) = parse(&words(&["--library", "/lib", "--backup", "/b/2026-12-15 120000"])) else { panic!("run") };
        assert_eq!(a.get(..3), Some(&words(&["--library", "/lib", "catalog.restore"])[..]));
        let params: Value = serde_json::from_str(a.last().map_or("", String::as_str)).unwrap();
        assert_eq!(params, json!({"backup": "/b/2026-12-15 120000"}), "no `confirm`: the command shows the plan and changes nothing");
        let Ok(Ask::Run(a)) = parse(&words(&["--library", "/lib", "--confirm", "--expect", "ab12", "--caches", "setAside"])) else { panic!("run") };
        let params: Value = serde_json::from_str(a.last().map_or("", String::as_str)).unwrap();
        assert_eq!(params, json!({"confirm": true, "expect": "ab12", "caches": "setAside"}));
    }

    #[test]
    fn list_undo_finish_and_rollback_are_one_thing_each() {
        assert!(matches!(parse(&words(&["--list", "--library", "/lib"])), Ok(Ask::Run(a)) if a.contains(&"catalog.backups".to_string())));
        assert!(matches!(parse(&words(&["--undo", "--stamp", "S"])), Ok(Ask::Run(a)) if a.contains(&"catalog.restoreUndo".to_string())));
        assert!(matches!(parse(&words(&["--finish", "--library", "/lib"])), Ok(Ask::Recover { finish: true, open: true, .. })));
        assert!(matches!(parse(&words(&["--rollback", "--library", "/lib", "--no-open"])), Ok(Ask::Recover { finish: false, open: false, .. })));
        assert!(parse(&words(&["--finish"])).is_err(), "it needs the folder");
        assert!(parse(&words(&["--finish", "--undo", "--library", "/l"])).is_err());
        assert!(parse(&words(&["--caches", "all"])).is_err());
        assert!(parse(&words(&["--bogus"])).is_err());
        assert!(parse(&words(&["--backup"])).is_err(), "a missing value");
    }
}
