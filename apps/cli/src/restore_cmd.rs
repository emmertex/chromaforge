//! `restore`: put a library back as a backup holds it (fork-owned; the commands are `catalog.backups`, `catalog.restore` and
//! `catalog.restoreUndo`, run through `run`, and a restore that stopped is finished or rolled back here, before the library is
//! opened: opening it is refused until then).

use serde_json::{Map, Value, json};

const USAGE: &str = "restore [--library DIR] [--list] [--backup PATH] [--caches auto|setAside|keep] [--confirm] [--expect DIGEST] [--undo [--stamp S]] [--finish|--rollback]";

/// What `restore` was asked.
enum Ask {
    /// Run a command with these `run` arguments.
    Run(Vec<String>),
    /// Run a restore command on the library in this folder without opening it first: listing and planning change nothing
    /// (opening may upgrade), and restoring or undoing works on a library that will not open.
    Look { library: String, id: &'static str, params: Map<String, Value> },
    /// Carry on (`true`) or put back (`false`) a restore that stopped in the library at this folder.
    Recover { library: String, finish: bool, open: bool },
}

fn parse(args: &[String]) -> Result<Ask, String> {
    let mut opts: Vec<String> = Vec::new();
    let mut params = Map::new();
    let (mut list, mut undo, mut finish, mut rollback, mut no_open) = (false, false, false, false, false);
    let mut library: Option<String> = None;
    let mut i = 0;
    let mut connect = false;
    while let Some(a) = args.get(i) {
        let start = i;
        if crate::run_opts::connect_option(args, &mut i)?.is_some() {
            connect = true;
            opts.extend_from_slice(args.get(start..=i).unwrap_or_default());
            i += 1;
            continue;
        }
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
    // an option this action has no use for is refused: taken and ignored, it would read as done
    let (action, takes): (&str, &[&str]) = match (finish, rollback, list, undo) {
        (true, ..) => ("--finish", &["--no-open"]),
        (_, true, ..) => ("--rollback", &["--no-open"]),
        (_, _, true, _) => ("--list", &["--connect"]),
        (_, _, _, true) => ("--undo", &["--connect", "--stamp"]),
        _ => ("a restore", &["--connect", "--backup", "--caches", "--confirm", "--expect"]),
    };
    let given = [("--connect", connect), ("--no-open", no_open)]
        .into_iter()
        .filter(|(_, given)| *given)
        .map(|(flag, _)| flag.to_string())
        .chain(params.keys().map(|key| format!("--{key}")));
    for flag in given {
        if !takes.contains(&flag.as_str()) {
            return Err(format!("{flag} does nothing with {action}: leave it out\n{USAGE}"));
        }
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
    if !connect && let Some(library) = library {
        return Ok(Ask::Look { library, id, params });
    }
    opts.push(id.into());
    opts.push(Value::Object(params).to_string());
    Ok(Ask::Run(opts))
}

/// Run `restore` with these arguments.
pub fn run(args: &[String]) -> Result<(), String> {
    match parse(args)? {
        Ask::Run(run_args) => super::run(&run_args),
        Ask::Look { library, id, mut params } => {
            let library = super::library_arg(&library)?;
            params.insert("library".into(), json!(library));
            let mut session = lcc_engine::Session::new().with_fs();
            let shown = session.execute(id, &Value::Object(params)).map_err(|e| super::library_error(&library, e))?;
            // (a restore or an undo leaves the library open: it is saved and let go)
            session.close_library().map_err(|e| super::library_error(&library, e))?;
            println!("{}", serde_json::to_string_pretty(&shown).map_err(|e| e.to_string())?);
            Ok(())
        }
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
        // the plan and the list of a named library are shown without opening it, which could upgrade it
        let Ok(Ask::Look { library, id, params }) = parse(&words(&["--library", "/lib", "--backup", "/b/2026-12-15 120000"])) else { panic!("look") };
        assert_eq!((library.as_str(), id), ("/lib", "catalog.restore"));
        assert_eq!(Value::Object(params), json!({"backup": "/b/2026-12-15 120000"}), "no `confirm`: the plan, and nothing changes");
        assert!(matches!(parse(&words(&["--library", "/lib", "--list"])), Ok(Ask::Look { id: "catalog.backups", .. })));
        // through a running app, or with no library named, the command runs as any other does
        for args in [&["--connect", "7980", "--library", "/lib", "--list"][..], &["--list"]] {
            assert!(matches!(parse(&words(args)), Ok(Ask::Run(_))), "{args:?}");
        }
        // the restore and the undo of a named library don't open it first, so they work on one that will not open
        let Ok(Ask::Look { id, params, .. }) = parse(&words(&["--library", "/lib", "--confirm", "--expect", "ab12", "--caches", "setAside"])) else {
            panic!("look")
        };
        assert_eq!((id, Value::Object(params)), ("catalog.restore", json!({"confirm": true, "expect": "ab12", "caches": "setAside"})));
        assert!(matches!(parse(&words(&["--library", "/lib", "--undo"])), Ok(Ask::Look { id: "catalog.restoreUndo", .. })));
    }

    #[test]
    fn list_undo_finish_and_rollback_are_one_thing_each() {
        assert!(matches!(parse(&words(&["--list", "--library", "/lib"])), Ok(Ask::Look { id: "catalog.backups", .. })));
        assert!(matches!(parse(&words(&["--undo", "--stamp", "S"])), Ok(Ask::Run(a)) if a.contains(&"catalog.restoreUndo".to_string())));
        assert!(matches!(parse(&words(&["--finish", "--library", "/lib"])), Ok(Ask::Recover { finish: true, open: true, .. })));
        assert!(matches!(parse(&words(&["--rollback", "--library", "/lib", "--no-open"])), Ok(Ask::Recover { finish: false, open: false, .. })));
        assert!(parse(&words(&["--finish"])).is_err(), "it needs the folder");
        assert!(parse(&words(&["--finish", "--undo", "--library", "/l"])).is_err());
        assert!(parse(&words(&["--caches", "all"])).is_err());
        assert!(parse(&words(&["--bogus"])).is_err());
        assert!(parse(&words(&["--backup"])).is_err(), "a missing value");
    }

    #[test]
    fn connect_is_read_as_run_reads_it() {
        let Ok(Ask::Run(args)) = parse(&words(&["--connect", "7980", "--list"])) else { panic!("run") };
        assert_eq!(args.get(..3), Some(&words(&["--connect", "7980", "catalog.backups"])[..]));
        for bad in [&["--connect", "", "--list"][..], &["--connect=", "--list"], &["--connect", "somewhere", "--list"]] {
            assert!(parse(&words(bad)).is_err(), "{bad:?}");
        }
    }
}
