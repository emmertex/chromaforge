//! `cull [OPTIONS] [FOLDER]` (issue #1996): Assisted Culling command line — wraps `photo.analyze`,
//! `cull.reevaluate`, `cull.stackBursts`, `cull.apply`, `cull.setBadge`, and `cull.report`.

use serde_json::{Map, Value, json};

const USAGE: &str = "cull [--demo] [--library DIR] [--import PATH]… [--connect [ADDR]] [--scope selection|view|folder|collection|catalog] [--collection ID] [--no-subfolders] [--ids 1,2,3] [--subject-focus N] [--eye-focus N] [--select-min N] [--require-eyes-open|--ignore-eyes-open] [--main-only|--everyone] [--misfire-sensitivity N|--no-misfires] [--exposure-sensitivity N|--no-exposure] [--document-sensitivity N|--no-documents] [--burst-gap S] [--similarity N] [--ignore-timestamp] [--stack-bursts] [--expanded] [--rescan] [--reset-overrides] [--reevaluate|--stack-only|--apply-only|--report|--set-badge select|reject|clear|auto] [--apply-flags] [--apply-ratings] [--use-suggested-stars] [--pick-best] [--reject-below N] [--select-stars N] [--review-stars N] [--reject-stars N] [--select-label C] [--review-label C] [--reject-label C] [--select-collection ID] [--review-collection ID] [--reject-collection ID] [--document-collection ID] [--move-from-collection ID] [--overwrite] [FOLDER]";

fn err(msg: impl AsRef<str>) -> String {
    format!("{}\nusage: {USAGE}", msg.as_ref())
}

fn parse_f64(flag: &str, v: &str) -> Result<f64, String> {
    let n: f64 = v.parse().map_err(|_| err(format!("{flag}: expected a number, got {v:?}")))?;
    if !n.is_finite() {
        return Err(err(format!("{flag}: number must be finite")));
    }
    Ok(n)
}

fn parse_u64(flag: &str, v: &str) -> Result<u64, String> {
    v.parse().map_err(|_| err(format!("{flag}: expected a positive integer id, got {v:?}")))
}

fn parse_ids(raw: &str) -> Result<Vec<u64>, String> {
    if raw.trim().is_empty() {
        return Err(err("--ids: list must not be empty"));
    }
    raw.split(',').map(|part| part.trim().parse::<u64>().map_err(|_| err(format!("--ids: invalid photo id {part:?}")))).collect()
}

/// Translate `cull` arguments into arguments for the CLI's `run` subcommand.
pub fn to_run_args(args: &[String]) -> Result<Vec<String>, String> {
    let mut prefix: Vec<String> = Vec::new();
    let mut params: Map<String, Value> = Map::new();
    let mut folder: Option<String> = None;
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
        match arg {
            "--help" | "-h" => return Err(format!("usage: {USAGE}")),
            "--demo" => prefix.push("--demo".into()),
            "--library" => {
                let v = need("--library", &mut i)?;
                prefix.push("--library".into());
                prefix.push(v);
            }
            "--import" => {
                let v = need("--import", &mut i)?;
                prefix.push("--import".into());
                prefix.push(v);
            }
            "--connect" => {
                prefix.push("--connect".into());
                if let Some(next) = args.get(i + 1)
                    && !next.starts_with('-')
                    && (next.contains(':') || next.chars().all(|c| c.is_ascii_digit()))
                {
                    i += 1;
                    prefix.push(next.clone());
                }
            }
            "--scope" => {
                let v = need("--scope", &mut i)?;
                if !matches!(v.as_str(), "selection" | "view" | "folder" | "collection" | "album" | "catalog") {
                    return Err(err(format!("--scope: expected selection|view|folder|collection|catalog, got {v:?}")));
                }
                params.insert("scope".into(), json!(v));
            }
            "--collection" | "--album" => {
                let v = need(arg, &mut i)?;
                params.insert("collection".into(), json!(parse_u64(arg, &v)?));
                params.entry("scope".to_string()).or_insert_with(|| json!("collection"));
            }
            "--no-subfolders" => {
                params.insert("subfolders".into(), json!(false));
            }
            "--ids" => {
                let v = need("--ids", &mut i)?;
                params.insert("ids".into(), json!(parse_ids(&v)?));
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
            pos => {
                if folder.is_some() {
                    return Err(err(format!("unexpected extra argument {pos:?}")));
                }
                folder = Some(pos.to_string());
            }
        }
        i += 1;
    }

    if let Some(dir) = folder {
        params.insert("scope".into(), json!("folder"));
        params.insert("path".into(), json!(dir));
    } else if !params.contains_key("ids") && !params.contains_key("scope") && command != "cull.setBadge" {
        params.insert("scope".into(), json!("catalog"));
    }
    // headless, the caller wants the answer; in the app (`--connect`), the activity stack shows it
    let connect = prefix.iter().any(|o| o == "--connect");
    if !connect && matches!(command, "photo.analyze" | "cull.stackBursts") {
        params.insert("wait".into(), json!(true));
    }

    prefix.push(command.into());
    prefix.push(Value::Object(params).to_string());
    Ok(prefix)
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
        let r = to_run_args(&s(&["/pics/wedding", "--reevaluate", "--select-min", "72"])).unwrap();
        assert_eq!(r[0], "cull.reevaluate");
        let p = params(&r);
        assert_eq!(p["scope"], "folder");
        assert_eq!(p["path"], "/pics/wedding");
        assert_eq!(p["selectMin"], 72.0);

        let r = to_run_args(&s(&["--collection", "7", "--apply-only", "--apply-flags", "--select-label", "green", "--document-collection", "9"]))
            .unwrap();
        assert_eq!(r[0], "cull.apply");
        let p = params(&r);
        assert_eq!(p["scope"], "collection");
        assert_eq!(p["collection"], 7);
        assert_eq!(p["selectLabel"], "green");
        assert_eq!(p["documentCollection"], 9);

        let r = to_run_args(&s(&["--ids", "1,2", "--set-badge", "select"])).unwrap();
        assert_eq!(r[0], "cull.setBadge");
        assert_eq!(params(&r)["badge"], "select");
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
