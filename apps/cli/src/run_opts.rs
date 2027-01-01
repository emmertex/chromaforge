//! `run`'s own options, read in one place for `run` and for every subcommand that builds a `run` line (`cull`,
//! `quality-scan`, `sync-folder`, `open-url`, `run-action`) or shares some of them (`mcp`, `restore`).

use lcc_mcp::DEFAULT_ADDR;

use crate::take_value;

/// One of `run`'s own options.
#[derive(Debug, PartialEq)]
pub(crate) enum RunOption {
    Demo,
    Library(String),
    Import(String),
    Script(String),
    /// The address to connect to.
    Connect(String),
    KeepGoing,
    SharedSettings,
}

/// The address a word after `--connect` names: `PORT` (on this computer) or `HOST:PORT`. `None` for any other word,
/// which is then the next argument: a command id, a `key=value`, an option or a folder. A folder whose name would
/// read as an address is written as a path (`./2024`, `./trip:2`).
pub(crate) fn address(word: &str) -> Option<String> {
    let port = |p: &str| p.bytes().all(|b| b.is_ascii_digit()) && p.parse::<u16>().is_ok();
    if word.starts_with('-') || word.contains('=') {
        return None;
    }
    match word.rsplit_once(':') {
        Some((host, p)) => (!host.is_empty() && !host.contains(['/', '\\']) && port(p)).then(|| word.to_string()),
        None => port(word).then(|| format!("127.0.0.1:{word}")),
    }
}

const EMPTY_ADDRESS: &str = "--connect: the address is empty (give PORT or HOST:PORT, or leave it out for this computer's default)";

/// Reads `--connect [ADDR]` / `--connect=ADDR` at `args[*i]`, leaving `*i` on the last word it took; `None` when the
/// word there is something else.
pub(crate) fn connect_option(args: &[String], i: &mut usize) -> Result<Option<String>, String> {
    let Some(word) = args.get(*i) else { return Ok(None) };
    if let Some(given) = word.strip_prefix("--connect=") {
        if given.is_empty() {
            return Err(EMPTY_ADDRESS.into());
        }
        return Ok(Some(address(given).unwrap_or_else(|| given.to_string())));
    }
    if word != "--connect" {
        return Ok(None);
    }
    match args.get(i.saturating_add(1)) {
        // an unset variable in a script, not "the default"
        Some(next) if next.is_empty() => Err(EMPTY_ADDRESS.into()),
        Some(next) => Ok(Some(match address(next) {
            Some(a) => {
                *i += 1;
                a
            }
            None => DEFAULT_ADDR.to_string(),
        })),
        None => Ok(Some(DEFAULT_ADDR.to_string())),
    }
}

/// Reads the `run` option at `args[*i]`, leaving `*i` on the last word it took; `None` when the word there is not one.
pub(crate) fn run_option(args: &[String], i: &mut usize) -> Result<Option<RunOption>, String> {
    if let Some(addr) = connect_option(args, i)? {
        return Ok(Some(RunOption::Connect(addr)));
    }
    let Some(word) = args.get(*i) else { return Ok(None) };
    Ok(Some(match word.as_str() {
        "--demo" => RunOption::Demo,
        "--keep-going" => RunOption::KeepGoing,
        "--shared-settings" => RunOption::SharedSettings,
        "--library" => RunOption::Library(take_value(args, i, "--library")?.to_string()),
        "--import" => RunOption::Import(take_value(args, i, "--import")?.to_string()),
        "--script" => RunOption::Script(take_value(args, i, "--script")?.to_string()),
        _ => return Ok(None),
    }))
}

/// The `run` options a subcommand was given, as typed, to go in front of its command.
#[derive(Default)]
pub(crate) struct PassThrough {
    pub words: Vec<String>,
    /// `--connect`: the running app does the work.
    pub connect: bool,
    /// `--library`: what is written is kept in that library.
    pub library: bool,
    /// `--demo` or `--import`: the headless session holds photos (which it forgets at exit without a library).
    pub photos: bool,
}

impl PassThrough {
    /// Takes the option at `args[*i]` when it is one of `run`'s, leaving `*i` on its last word.
    pub fn take(&mut self, args: &[String], i: &mut usize) -> Result<bool, String> {
        let start = *i;
        match run_option(args, i)? {
            Some(RunOption::Connect(_)) => self.connect = true,
            Some(RunOption::Library(_)) => self.library = true,
            Some(RunOption::Demo | RunOption::Import(_)) => self.photos = true,
            Some(RunOption::Script(_) | RunOption::KeepGoing | RunOption::SharedSettings) => {}
            None => return Ok(false),
        }
        self.words.extend_from_slice(args.get(start..=*i).unwrap_or_default());
        Ok(true)
    }

    /// Refuses a command that reads photos when the session it would run in has none: without this it reports
    /// success for having looked at nothing.
    pub fn need_photos(&self, command: &str) -> Result<(), String> {
        if self.connect || self.library || self.photos {
            return Ok(());
        }
        Err(format!("{command}: no photos to look at: give --library DIR, --connect (the running app), --import PATH or --demo"))
    }

    /// Refuses a command whose changes would be thrown away: a headless session without `--library` is gone at exit.
    pub fn need_somewhere_to_keep(&self, command: &str) -> Result<(), String> {
        if self.connect || self.library {
            return Ok(());
        }
        Err(format!("{command}: nothing would be kept: give --library DIR, or --connect to do it in the running app"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn an_address_is_a_port_or_a_host_and_port_and_nothing_else() {
        for (word, addr) in
            [("7980", "127.0.0.1:7980"), ("0", "127.0.0.1:0"), ("65535", "127.0.0.1:65535"), ("localhost:1", "localhost:1"), ("[::1]:80", "[::1]:80")]
        {
            assert_eq!(address(word).as_deref(), Some(addr), "{word}");
        }
        for word in [
            "",
            "65536",
            "20241227",
            "-1",
            "-x",
            "k=v:1",
            "a=1",
            "ui.inspect",
            "host:",
            ":80",
            "host:x",
            "./trip:2",
            "/p/a:1",
            "C:\\photos",
            "C:",
            "+80",
        ] {
            assert_eq!(address(word), None, "{word:?}");
        }
    }

    #[test]
    fn connect_takes_the_next_word_only_when_it_is_an_address() {
        let read = |v: &[&str]| {
            let mut i = 0;
            connect_option(&s(v), &mut i).map(|a| (a, i))
        };
        assert_eq!(read(&["--connect"]), Ok((Some(DEFAULT_ADDR.into()), 0)));
        assert_eq!(read(&["--connect", "7980"]), Ok((Some("127.0.0.1:7980".into()), 1)));
        assert_eq!(read(&["--connect", "library.info"]), Ok((Some(DEFAULT_ADDR.into()), 0)));
        assert_eq!(read(&["--connect=7980"]), Ok((Some("127.0.0.1:7980".into()), 0)));
        assert_eq!(read(&["--connect=myhost:1"]), Ok((Some("myhost:1".into()), 0)));
        assert_eq!(read(&["--demo"]), Ok((None, 0)));
        assert!(read(&["--connect", ""]).is_err());
        assert!(read(&["--connect="]).is_err());
    }

    /// One table through every subcommand that takes `run`'s options: the word after `--connect` is the address only
    /// when it is one, the subcommand's own word stays its own, and `run`'s other options pass through.
    #[test]
    fn every_subcommand_reads_run_options_the_same_way() {
        type Parse = fn(&[String]) -> Result<Vec<String>, String>;
        let link = lcc_engine::link::sync_link("/p/trip");
        let subcommands: [(&str, Parse, &str); 5] = [
            ("cull", crate::cull::to_run_args, "trip"),
            ("quality-scan", crate::quality_scan::to_run_args, "trip"),
            ("sync-folder", crate::sync_folder::sync_folder_args, "trip"),
            ("open-url", crate::sync_folder::open_url_args, &link),
            ("run-action", crate::run_action::to_run_args, "Warm"),
        ];
        for (name, parse, own) in subcommands {
            for given in [
                &["--connect"][..],
                &["--connect", "7980"],
                &["--connect=7980"],
                &["--connect", "localhost:1"],
                &["--connect", "--keep-going", "--shared-settings"],
            ] {
                let mut args = s(given);
                args.push(own.to_string());
                let line = parse(&args).unwrap_or_else(|e| panic!("{name} {given:?}: {e}"));
                // the options as typed, then the command and its params
                assert_eq!(line.get(..given.len()), Some(&s(given)[..]), "{name} {given:?}: {line:?}");
                assert_eq!(line.len(), given.len() + 2, "{name} {given:?}: {line:?}");
            }
            for bad in [&["--connect", ""][..], &["--connect="]] {
                let mut args = s(bad);
                args.push(own.to_string());
                assert!(parse(&args).is_err(), "{name} {bad:?}");
            }
        }
        // a folder whose name has a colon or is all digits past a port's range is a folder, not an address
        for folder in ["./trip:2", "20241227", "k=v:1"] {
            for parse in [crate::cull::to_run_args as Parse, crate::quality_scan::to_run_args, crate::sync_folder::sync_folder_args] {
                let line = parse(&s(&["--connect", folder])).unwrap_or_else(|e| panic!("{folder}: {e}"));
                assert_eq!(line.len(), 3, "{folder}: {line:?}");
                let params = line.last().map(String::as_str).unwrap_or_default();
                let name = folder.trim_start_matches("./");
                assert!(params.contains(name), "{folder}: {line:?}");
            }
        }
    }
}
