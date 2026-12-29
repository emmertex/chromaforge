//! `cull [OPTIONS] [FOLDER]` (issue #1996): Assisted Culling command line — wraps `photo.analyze`,
//! `cull.reevaluate`, `cull.stackBursts`, `cull.apply`, `cull.setBadge`, and `cull.report`.

use serde_json::{Map, Value, json};

use crate::run_opts::PassThrough;
use crate::targets::{Scope, Targets, Which};

const USAGE: &str = "cull [--demo] [--library DIR] [--import PATH]… [--connect [ADDR]] [--keep-going] [--scope selection|view|folder|collection|catalog] [--collection ID] [--no-subfolders] [--ids 1,2,3] [--subject-focus N] [--eye-focus N] [--select-min N] [--require-eyes-open|--ignore-eyes-open] [--main-only|--everyone] [--misfire-sensitivity N|--no-misfires] [--exposure-sensitivity N|--no-exposure] [--document-sensitivity N|--no-documents] [--burst-gap S] [--similarity N] [--ignore-timestamp] [--stack-bursts] [--expanded] [--rescan] [--reset-overrides] [--reevaluate|--stack-only|--apply-only|--report|--set-badge select|reject|clear|auto] [--apply-flags] [--apply-ratings] [--use-suggested-stars] [--pick-best] [--reject-below N] [--select-stars N] [--review-stars N] [--reject-stars N] [--select-label C] [--review-label C] [--reject-label C] [--select-collection ID] [--review-collection ID] [--reject-collection ID] [--document-collection ID] [--move-from-collection ID] [--overwrite] [FOLDER]";

fn err(msg: impl AsRef<str>) -> String {
    format!("{}\nusage: {USAGE}", msg.as_ref())
}

fn parse_f64(flag: &str, v: &str) -> Result<f64, String> {
    crate::finite_number(flag, v).map_err(err)
}

fn parse_u64(flag: &str, v: &str) -> Result<u64, String> {
    v.parse().map_err(|_| err(format!("{flag}: expected a positive integer id, got {v:?}")))
}

/// Translate `cull` arguments into arguments for the CLI's `run` subcommand.
pub fn to_run_args(args: &[String]) -> Result<Vec<String>, String> {
    let mut run = PassThrough::default();
    let mut params: Map<String, Value> = Map::new();
    let mut targets = Targets::default();
    let mut command: &str = "photo.analyze";
    let mut mode_set = false;
    let mut set_mode = |next: &'static str, current: &mut &str| -> Result<(), String> {
        if mode_set && *current != next {
            return Err(err("pick only one of --reevaluate, --stack-only, --apply-only, --report, or --set-badge"));
        }
        mode_set = true;
        *current = next;
        Ok(())
    };

    let mut i = 0usize;
    let need = |flag: &str, i: &mut usize| -> Result<String, String> {
        *i += 1;
        args.get(*i).cloned().ok_or_else(|| err(format!("{flag}: missing value")))
    };

    while let Some(arg) = args.get(i).map(String::as_str) {
        if run.take(args, &mut i).map_err(err)? {
            i += 1;
            continue;
        }
        match arg {
            "--help" | "-h" => return Err(format!("usage: {USAGE}")),
            "--scope" => {
                let v = need("--scope", &mut i)?;
                targets.scope(&v).map_err(err)?;
            }
            "--collection" | "--album" => {
                let v = need(arg, &mut i)?;
                targets.collection(arg, &v).map_err(err)?;
            }
            "--no-subfolders" => {
                params.insert("subfolders".into(), json!(false));
            }
            "--ids" => {
                let v = need("--ids", &mut i)?;
                targets.ids(&v).map_err(err)?;
            }
            "--subject-focus" => {
                let v = need(arg, &mut i)?;
                params.insert("subjectFocus".into(), json!(parse_f64(arg, &v)?));
            }
            "--eye-focus" => {
                let v = need(arg, &mut i)?;
                params.insert("eyeFocus".into(), json!(parse_f64(arg, &v)?));
            }
            "--select-min" => {
                let v = need(arg, &mut i)?;
                params.insert("selectMin".into(), json!(parse_f64(arg, &v)?));
            }
            "--require-eyes-open" => {
                params.insert("requireEyesOpen".into(), json!(true));
            }
            "--ignore-eyes-open" => {
                params.insert("requireEyesOpen".into(), json!(false));
            }
            "--main-only" => {
                params.insert("mainOnly".into(), json!(true));
            }
            "--everyone" => {
                params.insert("mainOnly".into(), json!(false));
            }
            "--misfire-sensitivity" => {
                let v = need(arg, &mut i)?;
                params.insert("detectMisfires".into(), json!(true));
                params.insert("misfireSensitivity".into(), json!(parse_f64(arg, &v)?));
            }
            "--no-misfires" => {
                params.insert("detectMisfires".into(), json!(false));
            }
            "--exposure-sensitivity" => {
                let v = need(arg, &mut i)?;
                params.insert("detectExposure".into(), json!(true));
                params.insert("exposureSensitivity".into(), json!(parse_f64(arg, &v)?));
            }
            "--no-exposure" => {
                params.insert("detectExposure".into(), json!(false));
            }
            "--document-sensitivity" => {
                let v = need(arg, &mut i)?;
                params.insert("detectDocuments".into(), json!(true));
                params.insert("documentSensitivity".into(), json!(parse_f64(arg, &v)?));
            }
            "--no-documents" => {
                params.insert("detectDocuments".into(), json!(false));
            }
            "--burst-gap" => {
                let v = need(arg, &mut i)?;
                params.insert("burstGap".into(), json!(parse_f64(arg, &v)?));
            }
            "--similarity" => {
                let v = need(arg, &mut i)?;
                params.insert("similarity".into(), json!(parse_f64(arg, &v)?));
            }
            "--ignore-timestamp" => {
                params.insert("ignoreTimestamp".into(), json!(true));
            }
            "--stack-bursts" => {
                params.insert("stackBursts".into(), json!(true));
            }
            "--expanded" => {
                params.insert("collapsed".into(), json!(false));
            }
            "--rescan" => {
                params.insert("rescan".into(), json!(true));
            }
            "--reset-overrides" => {
                params.insert("resetOverrides".into(), json!(true));
            }
            "--reevaluate" => set_mode("cull.reevaluate", &mut command)?,
            "--stack-only" => set_mode("cull.stackBursts", &mut command)?,
            "--apply-only" => set_mode("cull.apply", &mut command)?,
            "--report" => set_mode("cull.report", &mut command)?,
            "--set-badge" => {
                set_mode("cull.setBadge", &mut command)?;
                let v = need(arg, &mut i)?;
                if !matches!(v.to_ascii_lowercase().as_str(), "select" | "reject" | "clear" | "cleared" | "auto") {
                    return Err(err(format!("--set-badge: expected select|reject|clear|auto, got {v:?}")));
                }
                params.insert("badge".into(), json!(v));
            }
            "--apply-flags" => {
                params.insert("applyFlags".into(), json!(true));
            }
            "--apply-ratings" => {
                params.insert("applyRatings".into(), json!(true));
            }
            "--use-suggested-stars" => {
                params.insert("useSuggestedStars".into(), json!(true));
            }
            "--pick-best" => {
                params.insert("pickBest".into(), json!(true));
            }
            "--reject-below" => {
                let v = need(arg, &mut i)?;
                params.insert("rejectBelow".into(), json!(parse_f64(arg, &v)?));
            }
            "--select-stars" => {
                let v = need(arg, &mut i)?;
                params.insert("selectStars".into(), json!(parse_u64(arg, &v)?));
            }
            "--review-stars" => {
                let v = need(arg, &mut i)?;
                params.insert("reviewStars".into(), json!(parse_u64(arg, &v)?));
            }
            "--reject-stars" => {
                let v = need(arg, &mut i)?;
                params.insert("rejectStars".into(), json!(parse_u64(arg, &v)?));
            }
            "--select-label" => {
                let v = need(arg, &mut i)?;
                params.insert("selectLabel".into(), json!(v));
            }
            "--review-label" => {
                let v = need(arg, &mut i)?;
                params.insert("reviewLabel".into(), json!(v));
            }
            "--reject-label" => {
                let v = need(arg, &mut i)?;
                params.insert("rejectLabel".into(), json!(v));
            }
            "--select-collection" => {
                let v = need(arg, &mut i)?;
                params.insert("selectCollection".into(), json!(parse_u64(arg, &v)?));
            }
            "--review-collection" => {
                let v = need(arg, &mut i)?;
                params.insert("reviewCollection".into(), json!(parse_u64(arg, &v)?));
            }
            "--reject-collection" => {
                let v = need(arg, &mut i)?;
                params.insert("rejectCollection".into(), json!(parse_u64(arg, &v)?));
            }
            "--document-collection" => {
                let v = need(arg, &mut i)?;
                params.insert("documentCollection".into(), json!(parse_u64(arg, &v)?));
            }
            "--move-from-collection" => {
                let v = need(arg, &mut i)?;
                params.insert("moveFromCollection".into(), json!(parse_u64(arg, &v)?));
            }
            "--overwrite" => {
                params.insert("overwrite".into(), json!(true));
            }
            other if other.starts_with('-') => return Err(err(format!("unknown option {other:?}"))),
            pos => targets.folder(pos).map_err(err)?,
        }
        i += 1;
    }

    // one way of naming the photos, or none: then everything, except for a badge, which goes on the selection
    match targets.which().map_err(err)? {
        Which::Unsaid if command == "cull.setBadge" => {}
        Which::Unsaid => {
            params.insert("scope".into(), json!("catalog"));
        }
        Which::Ids(ids) => {
            params.insert("ids".into(), json!(ids));
        }
        Which::Folder(dir) => {
            params.insert("scope".into(), json!("folder"));
            params.insert("path".into(), json!(dir));
        }
        Which::Collection(id) => {
            params.insert("scope".into(), json!("collection"));
            params.insert("collection".into(), json!(id));
        }
        Which::Scope(scope) => {
            let name = match scope {
                Scope::Selection => "selection",
                Scope::View => "view",
                Scope::Folder => "folder",
                Scope::Collection => "collection",
                Scope::Catalog => "catalog",
            };
            params.insert("scope".into(), json!(name));
        }
    }
    run.need_photos("cull").map_err(err)?;
    // headless, the caller wants the answer; in the app (`--connect`), the activity stack shows it
    if !run.connect && matches!(command, "photo.analyze" | "cull.stackBursts") {
        params.insert("wait".into(), json!(true));
    }

    let mut line = run.words;
    line.push(command.into());
    line.push(Value::Object(params).to_string());
    Ok(line)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|x| (*x).to_string()).collect()
    }

    fn params(r: &[String]) -> Value {
        serde_json::from_str(r.last().unwrap()).unwrap()
    }

    #[test]
    fn bare_cull_targets_catalog_and_maps_thresholds() {
        let r = to_run_args(&s(&[
            "--library",
            "/cat",
            "--subject-focus",
            "45",
            "--eye-focus",
            "50",
            "--exposure-sensitivity",
            "70",
            "--no-documents",
            "--stack-bursts",
            "--ignore-timestamp",
        ]))
        .unwrap();
        assert_eq!(&r[..3], &s(&["--library", "/cat", "photo.analyze"])[..]);
        let p = params(&r);
        assert_eq!(p["scope"], "catalog");
        assert_eq!(p["subjectFocus"], 45.0);
        assert_eq!(p["eyeFocus"], 50.0);
        assert_eq!(p["exposureSensitivity"], 70.0);
        assert_eq!(p["detectDocuments"], false);
        assert_eq!(p["stackBursts"], true);
        assert_eq!(p["ignoreTimestamp"], true);
        assert_eq!(p["wait"], true);

        let conn = to_run_args(&s(&["--connect", "--stack-only"])).unwrap();
        assert_eq!(&conn[..2], &s(&["--connect", "cull.stackBursts"])[..]);
        assert!(params(&conn).get("wait").is_none(), "--connect starts in the app's activity stack");
    }

    #[test]
    fn modes_and_folder_and_collection_map_cleanly() {
        // absolute on every platform: a bare `/pics/wedding` gains a drive letter on Windows
        let wedding = std::env::temp_dir().join("pics").join("wedding");
        let r = to_run_args(&s(&["--library", "/cat", &wedding.to_string_lossy(), "--reevaluate", "--select-min", "72"])).unwrap();
        assert_eq!(r[2], "cull.reevaluate");
        let p = params(&r);
        assert_eq!(p["scope"], "folder");
        assert_eq!(p["path"].as_str().map(std::path::Path::new), Some(wedding.as_path()));
        assert_eq!(p["selectMin"], 72.0);
        // a folder typed relative to the current one is the photos under it
        let p = params(&to_run_args(&s(&["--library", "/cat", "wedding"])).unwrap());
        assert_eq!(p["path"].as_str().map(std::path::Path::new), Some(std::env::current_dir().unwrap().join("wedding").as_path()));

        let line = ["--demo", "--collection", "7", "--apply-only", "--apply-flags", "--select-label", "green", "--document-collection", "9"];
        let r = to_run_args(&s(&line)).unwrap();
        assert_eq!(r[1], "cull.apply");
        let p = params(&r);
        assert_eq!(p["scope"], "collection");
        assert_eq!(p["collection"], 7);
        assert_eq!(p["selectLabel"], "green");
        assert_eq!(p["documentCollection"], 9);

        let r = to_run_args(&s(&["--demo", "--ids", "1,2", "--set-badge", "select"])).unwrap();
        assert_eq!(r[1], "cull.setBadge");
        assert_eq!(params(&r)["badge"], "select");
    }

    /// With no photos named, a badge goes on the selection: the command gets no scope, which would badge everything.
    #[test]
    fn a_badge_with_no_photos_named_carries_no_scope() {
        for badge in ["select", "reject", "clear", "auto"] {
            let p = params(&to_run_args(&s(&["--library", "/cat", "--set-badge", badge])).unwrap());
            assert_eq!(p, json!({"badge": badge}));
        }
        let p = params(&to_run_args(&s(&["--library", "/cat", "--set-badge", "clear", "--scope", "catalog"])).unwrap());
        assert_eq!(p["scope"], "catalog");
    }

    #[test]
    fn rejects_conflicting_modes_and_bad_options() {
        for bad in [
            s(&["--reevaluate", "--stack-only"]),
            s(&["--set-badge", "maybe"]),
            s(&["--scope", "moon"]),
            s(&["--ids", "1,abc"]),
            s(&["--nope"]),
            s(&["a", "b"]),
        ] {
            assert!(to_run_args(&bad).is_err(), "{bad:?}");
        }
    }
}
