//! `cargo xtask windows`: verify every `egui::Window::new` in `crates/ui-egui/src` is registered in `crates/ui-egui/windows.json` (modal or reasoned exception)
//! with what it holds, and that the table made from the list in `docs/dialog-windows.md` is current (`--write` makes it again).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

const CRATE: &str = "crates/ui-egui";
const LIST: &str = "crates/ui-egui/windows.json";
const DOC: &str = "docs/dialog-windows.md";
const TABLE_START: &str = "<!-- windows:start, made by `cargo xtask windows --write` -->";
const TABLE_END: &str = "<!-- windows:end -->";
/// Where the kinds, and the smallest size of a window that names none, are written.
const SIZES: &str = "crates/ui-egui/src/dialog_window.rs";
/// The variants of `Dialog` that `panels/dialogs.rs` draws no window for: a screen, and one with an entry of its own.
const DRAWN_ELSEWHERE: [&str; 2] = ["Import", "Settings"];
/// `dialog_window::Kind`, as the list writes it.
const KINDS: [&str; 4] = ["question", "form", "content", "palette"];
/// `window_memory::Keeps`, as the list writes it: how long a window keeps the size and the place the user gives it.
const FIXED: &str = "fixed";
const UNTIL_QUIT: &str = "until quit";
const ACROSS_RESTARTS: &str = "across restarts";
/// The behaviour a plug-in's manifest names, and the function its saved name is made with.
const PLUG_INS: &str = "as its plug-in names";
const PLUG_INS_NAME: &str = "plugin_window(";
/// The settings the UI saves, and the sizes in them that an earlier version saved, which are only read once.
const STATE: &str = "src/state.rs";
const FROM_BEFORE: [&str; 3] = ["settings_size", "presets_manager_size", "profile_manager_size"];

#[derive(Debug, PartialEq, Default)]
pub struct Site {
    pub file: String,
    pub line: usize,
    pub function: Option<String>,
    pub holds: Holds,
    /// The width written in its `.held(…)`, when it is a plain number.
    pub width: Option<f64>,
    /// What it hands to a `.resizable(…)` of its own, as the list writes a palette's sides.
    pub sides: Option<String>,
    /// The first call that places it, or keeps it from being moved.
    pub placed: Option<&'static str>,
    /// The calls that hand egui a size of its own.
    pub sized: Vec<&'static str>,
    /// What its `.keeps(…)` says: the behaviour, as the list writes it (`None`: worked out while the app runs), and the name
    /// it is saved under, as the code writes it.
    pub keeps: Option<(Option<&'static str>, String)>,
    /// The lines of its `.keeps(…)` calls.
    pub keeps_at: Vec<usize>,
}

/// The calls that say where a window is.
const PLACES: [&str; 9] = ["drag_area", "anchor", "default_pos", "fixed_pos", "current_pos", "pivot", "movable", "default_rect", "fixed_rect"];

/// The calls that give egui a window's size, of which a palette may make the first ones: it opens as large as its tool needs.
const SIZED: [&str; 12] = [
    "default_size",
    "default_width",
    "default_height",
    "default_rect",
    "fixed_size",
    "fixed_rect",
    "min_size",
    "max_size",
    "min_width",
    "max_width",
    "min_height",
    "max_height",
];
const PALETTES_OWN: usize = 3;

/// What a window's `.held(…)` says it holds.
#[derive(Debug, PartialEq, Default)]
pub enum Holds {
    /// It has no `.held(…)`.
    #[default]
    Unsaid,
    /// One of [`KINDS`].
    Always(String),
    /// Worked out from the dialog it shows.
    ByDialog,
}

#[derive(Debug, PartialEq)]
pub struct Entry {
    pub name: String,
    pub file: String,
    pub function: String,
    pub id: Vec<String>,
    pub count: usize,
    /// The window itself, or each dialog it shows.
    pub shows: Vec<Size>,
    pub by_dialog: bool,
}

/// A row of the table.
#[derive(Debug, PartialEq, Default, Clone)]
pub struct Size {
    pub name: String,
    pub content: String,
    pub width: Option<f64>,
    pub compact_width: Option<f64>,
    pub opens: Option<String>,
    pub least: Option<String>,
    /// Its behaviour, when that isn't the usual one for what it holds.
    pub kept: Option<String>,
    /// The name it is saved under, when it is kept across restarts.
    pub saved_as: Option<String>,
    pub scrolls: bool,
    /// A palette's sides: `both`, `width` or `no`.
    pub resizable: Option<String>,
    /// Where a palette opens.
    pub at: Option<String>,
    /// The enum variant that opens it, for a window that shows several dialogs.
    pub variant: Option<String>,
}

pub fn run(root: &Path, args: &[&str]) -> Result<(), String> {
    match args {
        [] | ["--check"] => check(root),
        ["--write"] => write_table(root),
        _ => Err("usage: cargo xtask windows [--check | --write]".into()),
    }
}

fn read(root: &Path, file: &str) -> Result<String, String> {
    std::fs::read_to_string(root.join(file)).map_err(|e| format!("windows: can't read {file}: {e}"))
}

fn write_table(root: &Path) -> Result<(), String> {
    let entries = parse_list(&read(root, LIST)?)?;
    let doc = read(root, DOC)?;
    let new = with_table(&doc, &table(&entries, &min_size(&read(root, SIZES)?)?))?;
    if new != doc {
        std::fs::write(root.join(DOC), new).map_err(|e| format!("windows: can't write {DOC}: {e}"))?;
    }
    println!("windows: the table in {DOC} is current");
    Ok(())
}

/// `doc` with `table` between the markers.
fn with_table(doc: &str, table: &str) -> Result<String, String> {
    let doc = doc.replace("\r\n", "\n");
    let missing = || format!("windows: {DOC} has no table to fill: it goes between the lines \"{TABLE_START}\" and \"{TABLE_END}\"");
    let (before, rest) = doc.split_once(TABLE_START).ok_or_else(missing)?;
    let (_, after) = rest.split_once(TABLE_END).ok_or_else(missing)?;
    Ok(format!("{before}{TABLE_START}\n\n{table}\n{TABLE_END}{after}"))
}

/// `MIN_SIZE`, from the source of `dialog_window.rs`.
fn min_size(text: &str) -> Result<String, String> {
    let size = || {
        let (_, rest) = text.split_once("const MIN_SIZE: Vec2 = vec2(")?;
        let (w, h) = rest.split_once(')')?.0.split_once(", ")?;
        Some(format!("{} × {}", w.parse::<f64>().ok()?, h.parse::<f64>().ok()?))
    };
    size().ok_or_else(|| format!("windows: {SIZES} has no `const MIN_SIZE: Vec2 = vec2(width, height)` to read"))
}

/// `least`: the smallest size of a window that names none.
fn table(entries: &[Entry], least: &str) -> String {
    let mut out = String::from(
        "| Window | Holds | Resizes | Opens at | Smallest | Opens where | Behaviour | Body scrolls |\n|---|---|---|---|---|---|---|---|\n",
    );
    for e in entries {
        for s in &e.shows {
            let name = if e.by_dialog { format!("`{}`: {}", e.file.rsplit('/').next().unwrap_or(&e.file), s.name) } else { s.name.clone() };
            out.push_str(&s.row(&name, least));
        }
    }
    out
}

impl Size {
    fn sides(&self) -> &str {
        match (self.content.as_str(), &self.resizable) {
            ("palette", Some(r)) => r,
            _ if self.behaviour() == FIXED => "no",
            ("form" | "content", _) => "both",
            _ => "no",
        }
    }

    /// The enum variant of a dialog: the one it names, or its name with a capital.
    fn variant(&self) -> String {
        let named = || self.name.get(..1).unwrap_or_default().to_uppercase() + self.name.get(1..).unwrap_or_default();
        self.variant.clone().unwrap_or_else(named)
    }

    fn behaviour(&self) -> &str {
        self.kept.as_deref().unwrap_or(usual(&self.content))
    }

    fn row(&self, name: &str, usual: &str) -> String {
        let opens = match (&self.opens, self.width) {
            (Some(o), _) => o.clone(),
            (None, Some(w)) => format!("{w}"),
            (None, None) => "–".into(),
        };
        let opens = self.compact_width.map_or(opens.clone(), |w| format!("{opens}, {w} in Compact"));
        let moves = self.sides() != "no";
        let least = match &self.least {
            Some(l) => l.as_str(),
            None if moves && self.content != "palette" => usual,
            None => "–",
        };
        let scrolls = if self.scrolls { "yes" } else { "no" };
        let at = self.at.as_deref().unwrap_or("the middle");
        let name = name.replace('|', "\\|");
        format!("| {name} | {} | {} | {opens} | {least} | {at} | {} | {scrolls} |\n", self.content, self.sides(), self.behaviour())
    }
}

/// The behaviour of a window that names none: `Kind::usual` of `dialog_window.rs`.
fn usual(content: &str) -> &'static str {
    if content == "question" { FIXED } else { UNTIL_QUIT }
}

pub fn check(root: &Path) -> Result<(), String> {
    let entries = parse_list(&read(root, LIST)?)?;
    let mut sites = Vec::new();
    let mut texts = BTreeMap::new();
    for file in rust_files(&root.join(CRATE).join("src"))? {
        let text = std::fs::read_to_string(&file).map_err(|e| format!("windows: can't read {}: {e}", file.display()))?;
        let rel = file.strip_prefix(root.join(CRATE)).unwrap_or(&file).to_string_lossy().replace('\\', "/");
        sites.extend(scan(&rel, &text));
        texts.insert(rel, text);
    }
    let mut problems = problems(&sites, &entries, &texts);
    if !texts.contains_key(STATE) {
        problems.push(format!("{CRATE}/{STATE}: not there: name the file with the saved settings in `STATE` of xtask/src/windows.rs"));
    }
    let doc = read(root, DOC)?;
    if with_table(&doc, &table(&entries, &min_size(&read(root, SIZES)?)?))? != doc.replace("\r\n", "\n") {
        problems.push(format!("{DOC}: its table isn't the one {LIST} makes: run `cargo xtask windows --write`"));
    }
    if problems.is_empty() {
        println!("windows: OK ({} windows, each listed in {LIST})", sites.len());
        return Ok(());
    }
    for p in &problems {
        eprintln!("{p}");
    }
    Err(format!(
        "windows: {} problem(s). Every `egui::Window::new` in {CRATE}/src is listed in {LIST} by its file and function: \
         a modal (counted in `keyboard::modal_open`, holding egui's modal layer, with a row in the survey test \
         `tests_dialogs.rs`) or an exception with its reason (AGENTS.md), and says what it holds ({DOC})",
        problems.len()
    ))
}

pub fn parse_list(text: &str) -> Result<Vec<Entry>, String> {
    let v: serde_json::Value = serde_json::from_str(text).map_err(|e| format!("windows: {LIST} isn't valid JSON: {e}"))?;
    let list = v.get("windows").and_then(serde_json::Value::as_array).ok_or_else(|| format!("windows: {LIST} has no \"windows\" array"))?;
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    let mut saved = BTreeSet::new();
    for (i, w) in list.iter().enumerate() {
        let s = |k: &str| w.get(k).and_then(serde_json::Value::as_str).map(str::trim).filter(|s| !s.is_empty());
        let at = format!("{LIST}: entry {}", i + 1);
        let name = s("name").ok_or_else(|| format!("{at} has no name"))?;
        let at = format!("{at} ({name})");
        let file = s("file").ok_or_else(|| format!("{at} has no file"))?;
        let function = s("function").ok_or_else(|| format!("{at} has no function"))?;
        match s("kind") {
            Some("modal") => {}
            Some("exception") if s("reason").is_some() => {}
            Some("exception") => return Err(format!("{at}: an exception says why in \"reason\"")),
            _ => return Err(format!("{at}: \"kind\" is \"modal\" or \"exception\"")),
        }
        let id = match w.get("id") {
            None => Vec::new(),
            Some(serde_json::Value::Array(a)) if !a.is_empty() => a
                .iter()
                .map(|x| x.as_str().map(str::to_string))
                .collect::<Option<Vec<_>>>()
                .ok_or_else(|| format!("{at}: \"id\" is a list of strings"))?,
            Some(_) => return Err(format!("{at}: \"id\" is a list of strings")),
        };
        let count = match w.get("count") {
            None => 1,
            Some(c) => {
                c.as_u64().filter(|&c| c > 1).and_then(|c| usize::try_from(c).ok()).ok_or_else(|| format!("{at}: \"count\" is a number above 1"))?
            }
        };
        let by_dialog = w.get("shows").is_some();
        let shows = match w.get("shows") {
            None => vec![size(w, &at)?],
            Some(serde_json::Value::Array(a)) if !a.is_empty() => a.iter().map(|s| size(s, &at)).collect::<Result<Vec<_>, _>>()?,
            Some(_) => return Err(format!("{at}: \"shows\" is a list of dialogs")),
        };
        if by_dialog && w.get("content").is_some() {
            return Err(format!("{at}: \"content\" is said by each dialog in \"shows\", not by the window as well"));
        }
        if by_dialog && (w.get("kept").is_some() || w.get("savedAs").is_some()) {
            return Err(format!("{at}: \"kept\" and \"savedAs\" are said by the dialogs in \"shows\", not by the window"));
        }
        if count > 1 && shows.iter().any(|s| s.saved_as.is_some()) {
            return Err(format!("{at}: \"savedAs\" is one window's name, and this entry counts {count}: draw that one in a function of its own"));
        }
        for name in shows.iter().filter_map(|s| s.saved_as.as_ref()) {
            if !saved.insert(name.clone()) {
                return Err(format!("{at}: another window is saved as \"{name}\" too: each has a name of its own, or they share a size and a place"));
            }
        }
        if !seen.insert((file.to_string(), function.to_string())) {
            return Err(format!("{at}: {file} `{function}` is listed twice"));
        }
        out.push(Entry { name: name.to_string(), file: file.to_string(), function: function.to_string(), id, count, shows, by_dialog });
    }
    Ok(out)
}

/// What the list says of a window's (or a dialog's) size.
fn size(w: &serde_json::Value, at: &str) -> Result<Size, String> {
    let text = |k: &str| match w.get(k) {
        None => Ok(None),
        Some(v) => v.as_str().map(|s| Some(s.to_string())).ok_or_else(|| format!("{at}: \"{k}\" is a string")),
    };
    let number = |k: &str| match w.get(k) {
        None => Ok(None),
        Some(v) => v.as_f64().filter(|n| *n > 0.0).map(Some).ok_or_else(|| format!("{at}: \"{k}\" is a number of points")),
    };
    let name = text("name")?.filter(|n| !n.trim().is_empty()).ok_or_else(|| format!("{at}: a dialog in \"shows\" has no name"))?;
    let at = if at.contains(&name) { at.to_string() } else { format!("{at}, {name}") };
    let content = text("content")?.filter(|c| KINDS.contains(&c.as_str()));
    let content = content.ok_or_else(|| format!("{at}: \"content\" says what it holds: {}", KINDS.join(", ")))?;
    let resizable = text("resizable")?;
    match (content.as_str(), resizable.as_deref()) {
        ("palette", Some("both" | "width" | "no")) => {}
        ("palette", _) => return Err(format!("{at}: a palette's \"resizable\" is \"both\", \"width\" or \"no\"")),
        (_, None) => {}
        (_, Some(_)) => return Err(format!("{at}: only a palette says \"resizable\": what any other window holds decides it")),
    }
    let place = text("at")?.filter(|p| !p.trim().is_empty());
    match (content.as_str(), &place) {
        ("palette", None) => return Err(format!("{at}: a palette says where it opens, in \"at\"")),
        ("palette", _) | (_, None) => {}
        (_, Some(_)) => return Err(format!("{at}: only a palette says \"at\": any other window opens in the middle, or where it was left")),
    }
    let (kept, saved_as) = (text("kept")?, text("savedAs")?);
    match (content.as_str(), kept.as_deref()) {
        ("question", Some(_)) => return Err(format!("{at}: a question is always {FIXED}: it has no \"kept\"")),
        ("palette", Some(FIXED)) => return Err(format!("{at}: a palette can't be {FIXED}: it always keeps its place, at least {UNTIL_QUIT}")),
        (_, None | Some(FIXED | ACROSS_RESTARTS | PLUG_INS)) => {}
        (_, Some(_)) => {
            return Err(format!("{at}: \"kept\" is \"{FIXED}\", \"{ACROSS_RESTARTS}\" or \"{PLUG_INS}\"; left out, it is {UNTIL_QUIT}"));
        }
    }
    match (kept.as_deref() == Some(ACROSS_RESTARTS), saved_as.as_deref().map(str::trim)) {
        (true, None | Some("")) => return Err(format!("{at}: kept {ACROSS_RESTARTS}, it says the name it is saved under, in \"savedAs\"")),
        (false, Some(_)) => return Err(format!("{at}: only a window kept {ACROSS_RESTARTS} has a \"savedAs\"")),
        _ => {}
    }
    let scrolls = match w.get("scrolls") {
        None => true,
        Some(v) => v.as_bool().ok_or_else(|| format!("{at}: \"scrolls\" is true or false"))?,
    };
    let (width, opens) = (number("width")?, text("opens")?);
    if width.is_none() && opens.is_none() {
        return Err(format!("{at}: it says the size it opens at, in \"width\" or \"opens\""));
    }
    Ok(Size {
        name,
        content,
        width,
        compact_width: number("compactWidth")?,
        opens,
        least: text("least")?,
        kept,
        saved_as,
        scrolls,
        resizable,
        at: place,
        variant: text("variant")?,
    })
}

pub fn scan(file: &str, text: &str) -> Vec<Site> {
    let mut function = None;
    let mut out: Vec<Site> = Vec::new();
    // the last window found is still in its function, so the calls that follow are its own
    let (mut open, mut drawn) = (false, false);
    for (i, line) in text.lines().enumerate() {
        let code = line.split("//").next().unwrap_or_default();
        if let Some(name) = fn_name(code) {
            function = Some(name);
            open = false;
        }
        if code.contains("Window::new(") {
            out.push(Site { file: file.to_string(), line: i + 1, function: function.clone(), ..Site::default() });
            (open, drawn) = (true, false);
        }
        let Some(site) = out.last_mut().filter(|_| open) else { continue };
        if let Some((_, call)) = code.split_once(".held(")
            && site.holds == Holds::Unsaid
        {
            (site.holds, site.width) = held(call);
        }
        if site.placed.is_none() {
            site.placed = PLACES.into_iter().find(|p| code.contains(&format!(".{p}(")));
        }
        // (up to its `.show(…)`: what is drawn in it has sizes too)
        if !drawn {
            let before = code.split(".show(").next().unwrap_or_default();
            site.sized.extend(SIZED.into_iter().filter(|p| before.contains(&format!(".{p}("))));
            drawn = code.contains(".show(");
        }
        if let Some((_, args)) = code.split_once(".keeps(") {
            site.keeps_at.extend(code.matches(".keeps(").map(|_| i + 1));
            if site.keeps.is_none() {
                site.keeps = Some(keeps(args, text.lines().skip(i + 1)));
            }
        }
        if let Some((_, arg)) = code.split_once(".resizable(") {
            site.sides = Some(match arg.split(".held(").next().unwrap_or_default().trim_end().trim_end_matches([';', ')']) {
                "true" => "both".into(),
                "false" => "no".into(),
                "[true, false]" => "width".into(),
                other => format!("`{other}`"),
            });
        }
    }
    out
}

/// What the arguments of a `.held(…)` say: what the window holds, and its width when that is a plain number.
fn held(call: &str) -> (Holds, Option<f64>) {
    let kind = call.split(',').next().unwrap_or_default();
    let holds = match kind.rsplit_once("Kind::") {
        Some((_, k)) => Holds::Always(k.trim().to_lowercase()),
        None => Holds::ByDialog,
    };
    let args = call.split(".page(").next().unwrap_or_default();
    let width = args.rsplit_once(", ").and_then(|(_, w)| w.split(')').next()?.trim().parse().ok());
    (holds, width)
}

/// What the arguments of a `.keeps(…)` say, which start in `first` and may go on in the lines after it.
fn keeps<'a>(first: &'a str, after: impl Iterator<Item = &'a str>) -> (Option<&'static str>, String) {
    let (mut args, mut depth) = (String::new(), 0_usize);
    'args: for line in std::iter::once(first).chain(after) {
        for c in line.split("//").next().unwrap_or_default().chars() {
            match c {
                '(' => depth += 1,
                ')' if depth == 0 => break 'args,
                ')' => depth -= 1,
                _ => {}
            }
            args.push(c);
        }
    }
    let (behaviour, name) = args.split_once(',').unwrap_or((&args, ""));
    let behaviour = match behaviour.trim().rsplit_once("Keeps::").map(|(_, k)| k) {
        Some("Fixed") => Some(FIXED),
        Some("UntilQuit") => Some(UNTIL_QUIT),
        Some("AcrossRestarts") => Some(ACROSS_RESTARTS),
        _ => None,
    };
    (behaviour, name.trim().trim_end_matches(',').to_string())
}

/// The text a saved name stands for: a literal, or a `const` of this file or of the module its path names.
fn saved_name(code: &str, file: &str, texts: &BTreeMap<String, String>) -> Option<String> {
    let literal = |s: &str| s.trim().strip_prefix('"')?.split_once('"').map(|(name, _)| name.to_string());
    if let Some(name) = literal(code) {
        return Some(name);
    }
    let mut path = code.rsplit("::");
    let constant = path.next()?;
    let text = match path.next() {
        None | Some("self") => texts.get(file)?,
        Some(module) => {
            let ends = [format!("/{module}.rs"), format!("/{module}/mod.rs")];
            let mut files = texts.iter().filter(|(f, _)| ends.iter().any(|e| f.ends_with(e)));
            // (two modules of that name: it can't be told which)
            let (first, second) = (files.next()?, files.next());
            second.is_none().then_some(first.1)?
        }
    };
    literal(text.split_once(&format!("const {constant}: &str ="))?.1)
}

fn fn_name(code: &str) -> Option<String> {
    let ident = |c: char| c.is_alphanumeric() || c == '_';
    let mut rest = code;
    while let Some(at) = rest.find("fn ") {
        let before = rest[..at].chars().next_back();
        let after = rest[at + 3..].trim_start();
        rest = &rest[at + 3..];
        if before.is_some_and(ident) {
            continue;
        }
        let len = after.find(|c: char| !ident(c)).unwrap_or(after.len());
        let (name, tail) = after.split_at(len);
        if name.starts_with(|c: char| c.is_alphabetic() || c == '_') && (tail.starts_with('(') || tail.starts_with('<')) {
            return Some(name.to_string());
        }
    }
    None
}

pub fn problems(sites: &[Site], entries: &[Entry], texts: &BTreeMap<String, String>) -> Vec<String> {
    let mut out = Vec::new();
    let listed: BTreeSet<(&str, &str)> = entries.iter().map(|e| (e.file.as_str(), e.function.as_str())).collect();
    let mut found: BTreeMap<(&str, &str), Vec<usize>> = BTreeMap::new();
    for s in sites {
        let Some(function) = &s.function else {
            out.push(format!("{CRATE}/{}:{}: a window outside any function: the list names a window by the function that draws it", s.file, s.line));
            continue;
        };
        found.entry((s.file.as_str(), function.as_str())).or_default().push(s.line);
        if !listed.contains(&(s.file.as_str(), function.as_str())) {
            out.push(format!(
                "{CRATE}/{}:{}: the window in `{function}` isn't in {LIST}: add it as a modal or an exception with its reason",
                s.file, s.line
            ));
        }
    }
    for (file, text) in texts {
        let read: BTreeSet<usize> = sites.iter().filter(|s| s.file == *file).flat_map(|s| s.keeps_at.iter().copied()).collect();
        let calls = text.lines().enumerate().filter(|(_, l)| l.split("//").next().unwrap_or_default().contains(".keeps("));
        out.extend(calls.map(|(i, _)| i + 1).filter(|line| !read.contains(line)).map(|line| {
            format!("{CRATE}/{file}:{line}: a `.keeps(…)` away from its window: call it in the function that has the `Window::new`, after it")
        }));
    }
    out.extend(sizes_in_settings(texts.get(STATE).map(String::as_str).unwrap_or_default()));
    for e in entries {
        let Some(lines) = found.get(&(e.file.as_str(), e.function.as_str())) else {
            out.push(format!(
                "{LIST}: \"{}\": {} `{}` draws no window: remove the entry, or name the file and function it moved to",
                e.name, e.file, e.function
            ));
            continue;
        };
        if lines.len() != e.count {
            let at = lines.iter().map(|l| format!("{CRATE}/{}:{l}", e.file)).collect::<Vec<_>>().join(", ");
            out.push(format!(
                "{LIST}: \"{}\": `{}` has {} windows ({at}) where the list counts {}: list a new one as a modal or an exception \
                 (its own entry, or \"count\" when it is the same kind)",
                e.name,
                e.function,
                lines.len(),
                e.count
            ));
        }
        for s in sites.iter().filter(|s| s.file == e.file && s.function.as_deref() == Some(e.function.as_str())) {
            let why = disagreement(s, e).into_iter().chain(misbehaviour(s, e, texts));
            out.extend(why.map(|why| format!("{CRATE}/{}:{}: \"{}\": {why}", s.file, s.line, e.name)));
        }
        let text = texts.get(&e.file).map(String::as_str).unwrap_or_default();
        if e.by_dialog {
            out.extend(by_dialog(e, text));
        }
        for part in &e.id {
            if !text.contains(&format!("\"{part}\"")) {
                out.push(format!("{LIST}: \"{}\": its id part \"{part}\" isn't written in {}: correct the id or leave it out", e.name, e.file));
            }
        }
    }
    out
}

/// How a window's code and its entry differ in what it holds and the size it opens at.
fn disagreement(site: &Site, entry: &Entry) -> Option<String> {
    let first = entry.shows.first()?;
    if let Some(call) = site.placed.filter(|_| site.holds != Holds::Unsaid && site.holds != Holds::Always("palette".into())) {
        return Some(format!("it calls `.{call}(…)`: where a window opens is decided in `dialog_window.rs`, by what it holds ({DOC})"));
    }
    match &site.holds {
        Holds::Unsaid => return Some(format!("it says what it holds with `.held(Kind::…, id, width)` ({DOC})")),
        Holds::ByDialog if !entry.by_dialog => {
            return Some(format!("what it holds depends on the dialog it shows: list each dialog in \"shows\" ({LIST})"));
        }
        Holds::ByDialog => return None,
        Holds::Always(_) if entry.by_dialog => return Some(format!("it always holds the same, so it has no \"shows\" ({LIST})")),
        Holds::Always(k) if *k != first.content => return Some(format!("the code holds a {k}, {LIST} says {}", first.content)),
        Holds::Always(k) if k != "palette" && site.sides.is_some() => {
            return Some("it calls `.resizable(…)`: what a window holds decides that, in `dialog_window.rs`".into());
        }
        Holds::Always(_) => {}
    }
    if let Some(listed) = &first.resizable {
        // (egui's own default is both)
        let code = site.sides.as_deref().unwrap_or("both");
        if code != listed {
            return Some(format!("the user can drag these of its sides: {code}; {LIST} says {listed}"));
        }
    }
    let (code, listed) = (site.width?, first.width?);
    (code != listed).then(|| format!("the code asks for a width of {code}, {LIST} says {listed}"))
}

/// How a window's behaviour in the code, and the name it is saved under, differ from its entry.
fn misbehaviour(site: &Site, entry: &Entry, texts: &BTreeMap<String, String>) -> Option<String> {
    let palette = site.holds == Holds::Always("palette".into());
    if let Some(call) = site.sized.iter().find(|c| !palette || !SIZED[..PALETTES_OWN].contains(c)) {
        return Some(format!(
            "it calls `.{call}(…)`: the size a window opens at is in `.held(…)` or `.sized(…)`, and what the user gave it is remembered in `window_memory.rs` ({DOC})"
        ));
    }
    if site.keeps_at.len() > 1 {
        return Some("it calls `.keeps(…)` more than once: a window has one behaviour, named in one place".into());
    }
    if entry.by_dialog {
        let text = texts.get(&entry.file).map(String::as_str).unwrap_or_default();
        return dialogs_behaviour(site, entry, text, texts);
    }
    let first = entry.shows.first()?;
    let listed = first.behaviour();
    let Some((code, name)) = &site.keeps else {
        let code = usual(&first.content);
        return (listed != code).then(|| format!("the code names no behaviour, so it is {code}; {LIST} says {listed}"));
    };
    if first.content == "question" {
        return Some(format!("a question is always {FIXED}: its `.keeps(…)` does nothing"));
    }
    let code = match code {
        Some(code) => code,
        None if name.contains(PLUG_INS_NAME) => PLUG_INS,
        None => return Some("its `.keeps(…)` names one of the three behaviours, `Keeps::…`: only a plug-in's window works it out".into()),
    };
    if code != listed {
        return Some(format!("the code says {code}, {LIST} says {listed}"));
    }
    let saved = first.saved_as.as_ref()?;
    let found = saved_name(name, &entry.file, texts);
    (found.as_ref() != Some(saved)).then(|| match found {
        Some(found) => format!("the code saves it as \"{found}\", {LIST} as \"{saved}\" (a changed name loses what users gave the window)"),
        None => format!("the name it is saved under, `{name}`, can't be read: write it as text, or as a `const` of type `&str` in this file or in a module it names"),
    })
}

/// The same for a window that shows several dialogs: its `fn kept(…)` has the names of those kept across restarts.
fn dialogs_behaviour(site: &Site, entry: &Entry, text: &str, texts: &BTreeMap<String, String>) -> Option<String> {
    if let Some(s) = entry.shows.iter().find(|s| s.kept.as_deref().is_some_and(|k| k != ACROSS_RESTARTS)) {
        return Some(format!("{LIST} says {} of \"{}\": `fn kept(…)` only names dialogs kept {ACROSS_RESTARTS}", s.behaviour(), s.name));
    }
    let mut code = BTreeMap::new();
    if let Some((behaviour, _)) = &site.keeps {
        if *behaviour != Some(ACROSS_RESTARTS) {
            return Some(format!("its `.keeps(…)` is `Keeps::AcrossRestarts`, for the dialogs that `fn kept(…)` names ({DOC})"));
        }
        for (variant, name) in match kept_by_variant(text) {
            Ok(kept) => kept,
            Err(why) => return Some(why),
        } {
            let Some(name) = saved_name(&name, &entry.file, texts) else {
                return Some(format!(
                    "the name `{variant}` is saved under, `{name}`, can't be read: write it as text, or as a `const` of type `&str` in this file or in a module it names"
                ));
            };
            code.insert(variant, name);
        }
    }
    let listed: BTreeMap<_, _> = entry.shows.iter().filter_map(|s| Some((s.variant(), s.saved_as.clone()?))).collect();
    let mut names = BTreeSet::new();
    if let Some(twice) = code.values().find(|n| !names.insert(n.as_str())) {
        return Some(format!("two of its dialogs are saved as \"{twice}\": they would share a size and a place"));
    }
    let differs = code.keys().chain(listed.keys()).find(|v| code.get(*v) != listed.get(*v))?;
    let says = |m: &BTreeMap<String, String>| m.get(differs).map_or("doesn't save it".to_string(), |n| format!("saves it as \"{n}\""));
    Some(format!("`{differs}`: the code {}, {LIST} {}", says(&code), says(&listed)))
}

/// Each enum variant and the code of the name it is saved under, from the match in a file's `fn kept(`.
fn kept_by_variant(text: &str) -> Result<BTreeMap<String, String>, String> {
    let text = text.replace("\r\n", "\n");
    let (_, rest) = text.split_once("fn kept(").ok_or("no `fn kept(…)` with a match from each dialog kept across restarts to its name")?;
    let mut out = BTreeMap::new();
    let mut variants: Vec<String> = Vec::new();
    let plain =
        || "`fn kept(…)` isn't one match with plain arms, `Dialog::… => Some(name)` and `_ => None`: that is what this check reads".to_string();
    for line in rest.split("\n}").next().unwrap_or_default().lines().skip(1) {
        let code = line.split("//").next().unwrap_or_default();
        if code.split(|c: char| !c.is_alphanumeric()).any(|w| ["if", "let", "return", "matches"].contains(&w)) {
            return Err(plain());
        }
        let (pattern, name) = code.split_once("=>").map_or((code, None), |(p, n)| (p, Some(n.trim().trim_end_matches(','))));
        variants.extend(pattern.split("Dialog::").skip(1).map(|v| v.chars().take_while(|c| c.is_alphanumeric()).collect()));
        let Some(name) = name else { continue };
        match name.strip_prefix("Some(").and_then(|n| n.strip_suffix(')')) {
            Some(name) if !variants.is_empty() => out.extend(variants.drain(..).map(|v| (v, name.to_string()))),
            None if name == "None" => variants.clear(),
            _ => return Err(plain()),
        }
    }
    if variants.is_empty() && !out.is_empty() { Ok(out) } else { Err(plain()) }
}

/// The fields of the saved settings that look like a window's size or place kept by hand.
fn sizes_in_settings(text: &str) -> Vec<String> {
    const WORDS: [&str; 13] =
        ["size", "sizes", "pos", "position", "positions", "place", "places", "rect", "rects", "bounds", "window", "windows", "frame"];
    let field = |line: &str| -> Option<String> {
        let line = line.split("//").next()?.trim();
        let (name, kind) = line.strip_prefix("pub ").or_else(|| line.strip_prefix("pub(crate) ")).unwrap_or(line).split_once(": ")?;
        let named = name.split('_').any(|w| WORDS.contains(&w));
        let shaped = ["[f32; 2]", "[f32; 4]", "(f32, f32)", "Vec2", "Pos2", "Rect"].iter().any(|t| kind.contains(t));
        (named && shaped && !FROM_BEFORE.contains(&name)).then(|| name.to_string())
    };
    // (a field that isn't saved may be what it likes, and so may a parameter or a value, outside a `struct`)
    let (mut skipped, mut within) = (false, false);
    let at = text.lines().enumerate().filter_map(|(i, line)| {
        let code = line.trim();
        if line.trim_end().ends_with('{') && code.split(' ').any(|w| w == "struct") {
            within = true;
        } else if line.starts_with('}') {
            within = false;
        }
        if code.starts_with("#[") {
            skipped |= code.contains("serde(") && code.split(|c: char| !(c.is_alphanumeric() || c == '_')).any(|w| w == "skip");
            return None;
        }
        if code.starts_with("//") {
            return None;
        }
        let found = field(code).filter(|_| within && !skipped);
        skipped = false;
        Some((i + 1, found?))
    });
    at.map(|(line, name)| {
        format!("{CRATE}/{STATE}:{line}: `{name}` looks like a window's size or place saved by hand: give the window `.keeps(Keeps::AcrossRestarts, name)` instead ({DOC})")
    })
    .collect()
}

/// How the `kind(…)` of a window that shows several dialogs differs from its entry.
fn by_dialog(entry: &Entry, text: &str) -> Vec<String> {
    let at = |what: String| format!("{CRATE}/{}: {what}", entry.file);
    let kinds = match kinds_by_variant(text) {
        Ok(kinds) => kinds,
        Err(why) => return vec![at(why)],
    };
    let mut out = Vec::new();
    for (v, kind) in &kinds {
        match entry.shows.iter().find(|s| s.variant() == *v) {
            None if DRAWN_ELSEWHERE.contains(&v.as_str()) && entry.file.ends_with("panels/dialogs.rs") => {}
            None => out.push(at(format!("`{v}` isn't in the \"shows\" of \"{}\" ({LIST})", entry.name))),
            Some(s) if s.content != *kind => out.push(at(format!("`{v}` holds a {kind}, {LIST} says {}", s.content))),
            Some(_) => {}
        }
    }
    for s in entry.shows.iter().filter(|s| !kinds.contains_key(&s.variant())) {
        out.push(format!("{LIST}: \"{}\": no dialog `{}` in `kind(…)` of {}", s.name, s.variant(), entry.file));
    }
    out
}

/// Each enum variant and the kind it has, from the match in a file's `fn kind(`; an error for an arm that can't be read.
fn kinds_by_variant(text: &str) -> Result<BTreeMap<String, String>, String> {
    let text = text.replace("\r\n", "\n");
    let (_, rest) = text.split_once("fn kind(").ok_or("no `fn kind(…)` with a match from each dialog to what it holds")?;
    let body = rest.split("\n}").next().unwrap_or_default();
    let words = |s: &str| -> Vec<String> {
        s.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == ':')).filter(|w| !w.is_empty()).map(str::to_string).collect()
    };
    let mut out = BTreeMap::new();
    let mut arms = body.split("=>");
    // (what stands before an arrow is the end of the arm before it, and this arm's patterns)
    let mut before = arms.next().unwrap_or_default();
    for after in arms {
        let arm = words(after);
        let kind = arm.first().and_then(|w| w.rsplit_once("::")).filter(|(e, _)| *e == "Kind" || e.ends_with("::Kind"));
        let (_, kind) = kind.ok_or("an arm of `fn kind(…)` doesn't end in a plain `Kind::…`")?;
        if before.trim_end().strip_suffix('_').is_some_and(|b| b.ends_with([' ', '\n', '|'])) {
            return Err("`fn kind(…)` has a `_` arm, which would take a new dialog without a word: name each".into());
        }
        let patterns = words(before);
        let named = patterns.iter().filter_map(|w| w.rsplit_once("::")).filter(|(e, _)| e.ends_with("Dialog"));
        out.extend(named.map(|(_, v)| (v.to_string(), kind.to_lowercase())));
        before = after;
    }
    Ok(out)
}

fn rust_files(dir: &Path) -> Result<Vec<std::path::PathBuf>, String> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let read = std::fs::read_dir(&d).map_err(|e| format!("windows: can't read {}: {e}", d.display()))?;
        for entry in read {
            let path = entry.map_err(|e| format!("windows: can't read {}: {e}", d.display()))?.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|x| x == "rs") && !path.file_name().is_some_and(|n| n.to_string_lossy().starts_with("tests_")) {
                out.push(path);
            }
        }
    }
    out.sort();
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(file: &str, function: &str, id: &[&str]) -> Entry {
        Entry {
            name: function.into(),
            file: file.into(),
            function: function.into(),
            id: id.iter().map(|s| s.to_string()).collect(),
            count: 1,
            shows: vec![Size { content: "question".into(), ..Size::default() }],
            by_dialog: false,
        }
    }

    fn site(file: &str, line: usize, function: &str) -> Site {
        Site { file: file.into(), line, function: Some(function.into()), holds: Holds::Always("question".into()), ..Site::default() }
    }

    #[test]
    fn a_window_is_found_by_its_function_and_comments_are_skipped() {
        let text = "//! let shown = egui::Window::new(title).show(ctx, |ui| {});\nfn first() {}\npub(crate) fn roles_window(app: &mut A) {\n    egui::Window::new(tr(\"Roles\")) // egui::Window::new( in a comment\n}\n";
        assert_eq!(scan("src/m.rs", text), vec![Site { holds: Holds::Unsaid, ..site("src/m.rs", 4, "roles_window") }]);
    }

    #[test]
    fn a_function_pointer_type_isnt_a_function() {
        let text = "fn show(ctx: &Context) {\n    let close: fn(&mut Ui) = |_| {};\n    type F = fn(&mut X);\n    egui::Window::new(\"a\");\n}\nfn generic<T>() { egui::Window::new(\"b\"); }\n";
        let at: Vec<_> = scan("src/m.rs", text).into_iter().map(|s| s.function).collect();
        assert_eq!(at, vec![Some("show".into()), Some("generic".into())]);
    }

    #[test]
    fn a_second_window_in_a_listed_function_is_a_problem() {
        let site = |line| site("src/a.rs", line, "show");
        let texts = BTreeMap::from([("src/a.rs".to_string(), String::new())]);
        let p = problems(&[site(3), site(9)], &[entry("src/a.rs", "show", &[])], &texts);
        assert!(p.len() == 1 && p[0].contains("2 windows") && p[0].contains("src/a.rs:9"), "{p:?}");
        let two = Entry { count: 2, ..entry("src/a.rs", "show", &[]) };
        assert!(problems(&[site(3), site(9)], &[two], &texts).is_empty());
    }

    #[test]
    fn an_unlisted_window_and_a_stale_entry_are_both_problems() {
        let sites = vec![site("src/a.rs", 3, "new_one")];
        let texts = BTreeMap::from([("src/a.rs".to_string(), String::new())]);
        let p = problems(&sites, &[entry("src/a.rs", "gone", &[])], &texts);
        assert_eq!(p.len(), 2, "{p:?}");
        assert!(p[0].contains("src/a.rs:3") && p[0].contains("`new_one`") && p[0].contains("modal or an exception"), "{}", p[0]);
        assert!(p[1].contains("`gone` draws no window"), "{}", p[1]);
    }

    #[test]
    fn a_listed_window_passes_and_its_id_is_checked_against_the_file() {
        let sites = vec![site("src/a.rs", 3, "show")];
        let texts = BTreeMap::from([("src/a.rs".to_string(), "egui::Id::new(\"here\")".to_string())]);
        assert!(problems(&sites, &[entry("src/a.rs", "show", &["here"])], &texts).is_empty());
        let p = problems(&sites, &[entry("src/a.rs", "show", &["here", "elsewhere"])], &texts);
        assert!(p.len() == 1 && p[0].contains("\"elsewhere\""), "{p:?}");
    }

    #[test]
    fn a_bad_list_is_an_error_not_a_panic() {
        for (text, says) in [
            ("not json", "isn't valid JSON"),
            ("{}", "no \"windows\" array"),
            (r#"{"windows": [{"name": "W", "file": "f", "function": "g", "kind": "exception"}]}"#, "says why"),
            (r#"{"windows": [{"name": "W", "file": "f", "function": "g", "kind": "floating"}]}"#, "\"kind\" is"),
            (r#"{"windows": [{"name": "W", "file": "f", "function": "g", "kind": "modal", "id": "x"}]}"#, "list of strings"),
            (r#"{"windows": [{"name": "W", "function": "g", "kind": "modal"}]}"#, "has no file"),
            (
                r#"{"windows": [{"name": "W", "file": "f", "function": "g", "kind": "modal", "content": "form", "width": 1}, {"name": "V", "file": "f", "function": "g", "kind": "modal", "content": "form", "width": 1}]}"#,
                "listed twice",
            ),
            (r#"{"windows": [{"name": "W", "file": "f", "function": "g", "kind": "modal", "count": 1}]}"#, "above 1"),
            (r#"{"windows": [{"name": "W", "file": "f", "function": "g", "kind": "modal"}]}"#, "says what it holds"),
            (r#"{"windows": [{"name": "W", "file": "f", "function": "g", "kind": "modal", "content": "form"}]}"#, "opens at"),
            (r#"{"windows": [{"name": "W", "file": "f", "function": "g", "kind": "modal", "content": "form", "width": "1"}]}"#, "number of points"),
            (
                r#"{"windows": [{"name": "W", "file": "f", "function": "g", "kind": "modal", "content": "form", "width": 1, "resizable": "no"}]}"#,
                "only a palette",
            ),
            (r#"{"windows": [{"name": "W", "file": "f", "function": "g", "kind": "modal", "content": "palette", "width": 1}]}"#, "a palette's"),
            (
                r#"{"windows": [{"name": "W", "file": "f", "function": "g", "kind": "modal", "content": "palette", "resizable": "no", "width": 1}]}"#,
                "where it opens",
            ),
            (r#"{"windows": [{"name": "W", "file": "f", "function": "g", "kind": "modal", "content": "form", "width": 1, "at": "x"}]}"#, "\"at\""),
            (
                r#"{"windows": [{"name": "W", "file": "f", "function": "g", "kind": "modal", "content": "question", "width": 1, "kept": "fixed"}]}"#,
                "always fixed",
            ),
            (
                r#"{"windows": [{"name": "W", "file": "f", "function": "g", "kind": "modal", "content": "form", "width": 1, "kept": "for ever"}]}"#,
                "left out",
            ),
            (
                r#"{"windows": [{"name": "W", "file": "f", "function": "g", "kind": "modal", "content": "form", "width": 1, "kept": "across restarts"}]}"#,
                "in \"savedAs\"",
            ),
            (
                r#"{"windows": [{"name": "W", "file": "f", "function": "g", "kind": "modal", "content": "form", "width": 1, "savedAs": "w"}]}"#,
                "has a \"savedAs\"",
            ),
            (
                r#"{"windows": [{"name": "W", "file": "f", "function": "g", "kind": "modal", "content": "form", "width": 1, "kept": "across restarts", "savedAs": "w"}, {"name": "V", "file": "f", "function": "h", "kind": "modal", "shows": [{"name": "v", "content": "form", "width": 1, "kept": "across restarts", "savedAs": "w"}]}]}"#,
                "saved as \"w\" too",
            ),
            (
                r#"{"windows": [{"name": "W", "file": "f", "function": "g", "kind": "modal", "content": "form", "width": 1, "count": 2, "kept": "across restarts", "savedAs": "w"}]}"#,
                "one window's name",
            ),
            (
                r#"{"windows": [{"name": "W", "file": "f", "function": "g", "kind": "modal", "savedAs": "w", "shows": [{"name": "v", "content": "form", "width": 1}]}]}"#,
                "not by the window",
            ),
            (
                r#"{"windows": [{"name": "W", "file": "f", "function": "g", "kind": "exception", "reason": "r", "content": "palette", "resizable": "no", "at": "x", "width": 1, "kept": "fixed"}]}"#,
                "can't be fixed",
            ),
            (r#"{"windows": [{"name": "W", "file": "f", "function": "g", "kind": "modal", "shows": []}]}"#, "list of dialogs"),
            (r#"{"windows": [{"name": "W", "file": "f", "function": "g", "kind": "modal", "shows": [{"content": "form"}]}]}"#, "has no name"),
        ] {
            let e = parse_list(text).expect_err(text);
            assert!(e.contains(says), "{text}: {e}");
        }
    }

    #[test]
    fn a_window_that_holds_something_else_than_the_list_says_is_a_problem() {
        let code = |calls: &str| {
            scan("src/a.rs", &format!("fn show() {{\n    egui::Window::new(\"a\")\n        {calls}\n}}\nfn next() {{ x.resizable(true) }}\n"))
        };
        let say = |calls: &str, e: &Entry| {
            let texts = BTreeMap::from([("src/a.rs".to_string(), String::new())]);
            problems(&code(calls), std::slice::from_ref(e), &texts).join("\n")
        };
        let mut listed = entry("src/a.rs", "show", &[]);
        listed.shows[0].width = Some(420.0);
        assert_eq!(say(".held(crate::dialog_window::Kind::Question, id, 420.0)", &listed), "");
        assert_eq!(say(".held(Kind::Question, id, 420.0).page((a, b)).show(ctx, |ui| {", &listed), "", "the page isn't the width");
        assert_eq!(say(".held(Kind::Question, id, WIDTH)", &listed), "", "a width with a name is left to the survey of the windows");
        assert!(say(".held(Kind::Form, id, 420.0)", &listed).contains("the code holds a form"), "another kind");
        assert!(say(".held(Kind::Question, id, 380.0)", &listed).contains("a width of 380"), "another width");
        assert!(say(".show(ctx, |ui| {", &listed).contains("says what it holds"), "no kind at all");
        assert!(say(".resizable(true).held(Kind::Question, id, 420.0)", &listed).contains("`.resizable(…)`"), "its own sides");
        for call in [".anchor(a, b)", ".default_pos(p)", ".fixed_pos(p)", ".pivot(a)", ".movable(false)"] {
            assert!(say(&format!("{call}.held(Kind::Question, id, 420.0)"), &listed).contains(call.split('(').next().unwrap()), "{call}");
        }
        assert!(say(".held(kind(&dialog), id, 420.0)", &listed).contains("each dialog in \"shows\""), "one of several");
        listed.by_dialog = true;
        assert!(say(".held(Kind::Question, id, 420.0)", &listed).contains("no \"shows\""), "always the same");
    }

    #[test]
    fn a_palettes_sides_are_the_lists() {
        let mut e = entry("src/a.rs", "show", &[]);
        e.shows[0] = Size { content: "palette".into(), resizable: Some("width".into()), ..Size::default() };
        let say = |calls: &str| {
            let sites = scan("src/a.rs", &format!("fn show() {{ egui::Window::new(\"a\"){calls}.held(Kind::Palette, id, None) }}"));
            problems(&sites, std::slice::from_ref(&e), &BTreeMap::new()).join("\n")
        };
        assert_eq!(say(".resizable([true, false])"), "");
        assert!(say(".resizable(false)").contains(": no;"), "{}", say(".resizable(false)"));
        assert!(say("").contains(": both;"), "egui's default");
        assert!(say(".resizable(on)").contains("`on`"), "one the check can't read");
        assert_eq!(say(".default_pos(p).resizable([true, false])"), "", "it opens where its tool needs it");
    }

    #[test]
    fn a_windows_behaviour_and_saved_name_are_the_lists() {
        let texts = BTreeMap::from([
            ("src/a.rs".to_string(), "pub const KEPT: &str = \"here\";".to_string()),
            ("src/panels/other.rs".to_string(), "pub const KEPT: &str = \"there\";".to_string()),
            ("src/one/same.rs".to_string(), "pub const KEPT: &str = \"here\";".to_string()),
            ("src/two/same.rs".to_string(), "pub const KEPT: &str = \"there\";".to_string()),
        ]);
        let say = |content: &str, kept: Option<&str>, saved: Option<&str>, calls: &str| {
            let mut e = entry("src/a.rs", "show", &[]);
            let resizable = (content == "palette").then(|| "both".to_string());
            e.shows[0] =
                Size { content: content.into(), kept: kept.map(str::to_string), saved_as: saved.map(str::to_string), resizable, ..Size::default() };
            let kind = content[..1].to_uppercase() + &content[1..];
            let sites = scan(
                "src/a.rs",
                &format!("fn show() {{\n    egui::Window::new(\"a\")\n        .held(Kind::{kind}, id, None)\n        {calls}\n}}\n"),
            );
            problems(&sites, &[e], &texts).join("\n")
        };
        let across = Some(ACROSS_RESTARTS);
        assert_eq!(say("form", None, None, ""), "", "the usual one");
        assert_eq!(say("form", None, None, ".keeps(Keeps::UntilQuit, \"\")"), "", "the usual one, named");
        assert_eq!(say("form", Some(FIXED), None, ".keeps(Keeps::Fixed, \"\")"), "");
        for name in ["\"here\"", "KEPT", "self::KEPT", "crate::a::KEPT"] {
            assert_eq!(say("content", across, Some("here"), &format!(".keeps(crate::window_memory::Keeps::AcrossRestarts, {name})")), "", "{name}");
        }
        assert_eq!(
            say("palette", across, Some("there"), ".keeps(\n            Keeps::AcrossRestarts,\n            crate::panels::other::KEPT,\n        )"),
            ""
        );
        assert!(say("form", across, Some("here"), "").contains("names no behaviour, so it is until quit"), "only the list has it");
        assert!(say("form", None, None, ".keeps(Keeps::AcrossRestarts, KEPT)").contains("the code says across restarts"), "only the code has it");
        assert!(say("form", Some(FIXED), None, ".keeps(Keeps::AcrossRestarts, KEPT)").contains("says fixed"), "another");
        assert!(say("form", across, Some("here"), ".keeps(Keeps::AcrossRestarts, \"hear\")").contains("saves it as \"hear\""), "another name");
        assert!(say("form", across, Some("here"), ".keeps(Keeps::AcrossRestarts, name)").contains("can't be read"), "a name worked out");
        let same = say("form", across, Some("here"), ".keeps(Keeps::AcrossRestarts, crate::two::same::KEPT)");
        assert!(same.contains("can't be read"), "two modules of that name: never a guess: {same}");
        assert!(say("question", None, None, ".keeps(Keeps::AcrossRestarts, KEPT)").contains("always fixed"), "a question");
        assert_eq!(say("form", Some(PLUG_INS), None, ".keeps(d.keeps, plugin_window(&d.plugin, &d.command))"), "", "a plug-in's");
        assert!(say("form", None, None, ".keeps(d.keeps, KEPT)").contains("one of the three"), "one worked out");
        assert!(say("form", None, None, ".default_size(saved)").contains("`.default_size(…)`"), "a size of its own");
        for call in ["fixed_size", "fixed_rect", "default_rect", "min_size", "max_height"] {
            for before in ["", ".default_width(300.0)", ".default_width(300.0)\n        "] {
                let said = say("palette", None, None, &format!("{before}.{call}(saved)"));
                assert!(said.contains(&format!("`.{call}(…)`")), "a palette's as well: {before}{call}: {said}");
            }
        }
        assert!(say("form", None, None, ".fixed_size(s).show(ctx, |ui| {").contains("`.fixed_size(…)`"), "all on one line");
        assert_eq!(say("form", None, None, ".show(ctx, |ui| ui.add(Button::new(a).min_size(b)))"), "", "a size of what is in it");
        let two = "; let w = if phone { w.keeps(Keeps::Fixed, \"\") } else { w.keeps(Keeps::AcrossRestarts, KEPT) };";
        assert!(say("form", Some(FIXED), None, two).contains("more than once"), "two on one line");
        assert!(say("form", Some(FIXED), None, &two.replace("else", "\nelse")).contains("more than once"), "and on two");
        assert_eq!(say("palette", None, None, ".default_width(300.0)"), "", "a palette opens as wide as its tool needs");
    }

    #[test]
    fn the_dialogs_kept_across_restarts_are_the_lists() {
        let row = |name: &str, saved: Option<&str>| Size {
            name: name.into(),
            content: "form".into(),
            kept: saved.map(|_| ACROSS_RESTARTS.into()),
            saved_as: saved.map(str::to_string),
            ..Size::default()
        };
        let texts = BTreeMap::from([("src/b.rs".to_string(), "const KEPT: &str = \"bee\";".to_string())]);
        let say = |keeps: &str, arms: &str, shows: Vec<Size>| {
            let site = scan("src/a.rs", &format!("fn show() {{ Window::new(t).held(kind(&d), id, w){keeps}; }}")).remove(0);
            let text = format!("fn kept(d: &Dialog) -> Option<&'static str> {{\n    match d {{\n{arms}\n    }}\n}}\n");
            dialogs_behaviour(&site, &Entry { shows, by_dialog: true, ..entry("src/a.rs", "show", &[]) }, &text, &texts).unwrap_or_default()
        };
        let keeps = ".keeps(Keeps::AcrossRestarts, name)";
        let arms = "        Dialog::Ask { .. }\n        | Dialog::Tell => Some(crate::b::KEPT),\n        _ => None,";
        let one = "        Dialog::Ask { .. } => Some(crate::b::KEPT),\n        _ => None,";
        assert_eq!(say(keeps, one, vec![row("ask", Some("bee")), row("tell", None)]), "");
        assert_eq!(say("", one, vec![row("ask", None)]), "", "a window that keeps none");
        assert!(say(keeps, arms, vec![row("ask", Some("bee")), row("tell", None)]).contains("two of its dialogs"));
        assert!(say(keeps, one, vec![row("ask", None)]).contains("saves it as \"bee\""), "only the code has it");
        assert!(say("", one, vec![row("ask", Some("bee"))]).contains("the code doesn't save it"), "only the list has it");
        assert!(say(keeps, one, vec![row("ask", Some("wasp"))]).contains("as \"wasp\""), "another name");
        assert!(say(".keeps(Keeps::UntilQuit, name)", one, vec![row("ask", Some("bee"))]).contains("`Keeps::AcrossRestarts`"));
        assert!(say(keeps, "        Dialog::Ask => other(d),", vec![row("ask", Some("bee"))]).contains("isn't one match"));
        for arms in [
            "matches!(dialog, Dialog::Ask { .. }).then_some(KEPT)",
            "        Dialog::Ask { .. } if wide => Some(crate::b::KEPT),\n        _ => None,",
            "        if let Dialog::Tell = d { return Some(KEPT) }\n        Dialog::Ask => Some(crate::b::KEPT),",
            "        Dialog::Ask { .. }",
            "        other_kept(dialog)",
        ] {
            assert!(say(keeps, arms, vec![row("ask", Some("bee"))]).contains("isn't one match"), "{arms}");
        }
        let fixed = Size { kept: Some(FIXED.into()), ..row("ask", None) };
        assert!(say(keeps, one, vec![fixed]).contains("only names dialogs kept across restarts"));
    }

    #[test]
    fn a_window_size_saved_by_hand_is_a_problem() {
        let text = "pub struct UiState {\n    pub settings_size: Option<[f32; 2]>,\n    pub scope_size: Option<[f32; 2]>,\n    pub tool_pos: egui::Pos2, // where\n    pub thumb_size: f32,\n    pub places: Vec<String>,\n}\n";
        let found = |text: &str| problems(&[], &[], &BTreeMap::from([(STATE.to_string(), text.to_string())]));
        let two = found(text);
        assert!(two.len() == 2 && two[0].contains(":3: `scope_size`") && two[1].contains(":4: `tool_pos`"), "{two:?}");
        for field in ["pub window_sizes: BTreeMap<String, [f32; 2]>,", "pub(crate) scope_bounds: Option<[f32; 4]>,", "mask_window: [f32; 4],"] {
            assert_eq!(found(&format!("struct S {{\n    {field}\n}}")).len(), 1, "{field}");
        }
        let skipped = "pub struct S {\n    #[serde(skip)]\n    /// Where it is.\n    pub drag_pos: Option<Pos2>,\n    #[serde(default, skip)]\n    pub last_pos: Pos2,\n    #[serde(skip_serializing_if = \"Option::is_none\")]\n    pub next_pos: Option<Pos2>,\n}\nimpl Default for S {\n    fn default() -> Self {\n        Self {\n            drag_pos: Pos2::ZERO,\n        }\n    }\n}\nfn at(\n    pos: Pos2,\n) {}\n";
        let one = found(skipped);
        assert!(one.len() == 1 && one[0].contains("`next_pos`"), "one that isn't saved is left alone: {one:?}");
    }

    #[test]
    fn a_behaviour_named_away_from_its_window_is_a_problem() {
        let text = "fn show() {\n    egui::Window::new(a).held(Kind::Form, id, None).keeps(Keeps::Fixed, \"\");\n}\nfn helper(w: W) -> W {\n    w.keeps(Keeps::AcrossRestarts, \"x\")\n}\n";
        let mut e = entry("src/a.rs", "show", &[]);
        e.shows[0] = Size { content: "form".into(), kept: Some(FIXED.into()), ..Size::default() };
        let texts = BTreeMap::from([("src/a.rs".to_string(), text.to_string())]);
        let p = problems(&scan("src/a.rs", text), &[e], &texts);
        assert!(p.len() == 1 && p[0].contains("src/a.rs:5: a `.keeps(…)` away"), "{p:?}");
    }

    #[test]
    fn a_window_of_several_dialogs_is_checked_with_the_rest() {
        let text = "fn kind(d: &Dialog) -> Kind {\n    match d {\n        Dialog::Ask => Kind::Form,\n    }\n}\nfn kept(d: &Dialog) -> N {\n    match d {\n        Dialog::Ask => Some(\"bee\"),\n        _ => None,\n    }\n}\nfn show() {\n    Window::new(t).held(kind(&d), id, w).keeps(Keeps::AcrossRestarts, name);\n}\n";
        let shows = vec![Size { name: "ask".into(), content: "form".into(), ..Size::default() }];
        let e = Entry { shows, by_dialog: true, ..entry("src/a.rs", "show", &[]) };
        let p = problems(&scan("src/a.rs", text), &[e], &BTreeMap::from([("src/a.rs".to_string(), text.to_string())]));
        assert!(p.len() == 1 && p[0].contains("saves it as \"bee\""), "{p:?}");
    }

    #[test]
    fn each_dialog_of_a_window_is_the_lists() {
        let code = "fn kind(d: &Dialog) -> Kind {\n    use a::Kind;\n    match d {\n        Dialog::Ask { .. }\n        | Dialog::Tell => Kind::Question,\n        #[cfg(x)]\n        Dialog::Fill(_) => Kind::Form,\n    }\n}\nfn other() { Dialog::Else; Kind::Content }\n";
        let row = |name: &str, content: &str| Size { name: name.into(), content: content.into(), ..Size::default() };
        let say = |shows: Vec<Size>| by_dialog(&Entry { shows, by_dialog: true, ..entry("src/a.rs", "show", &[]) }, code).join("\n");
        let named = Size { variant: Some("Fill".into()), ..row("Fill It In", "form") };
        assert_eq!(say(vec![row("ask", "question"), row("tell", "question"), named.clone()]), "");
        assert!(say(vec![row("ask", "form"), row("tell", "question"), named.clone()]).contains("`Ask` holds a question"));
        assert!(say(vec![row("ask", "question"), named.clone()]).contains("`Tell` isn't in"));
        assert!(say(vec![row("ask", "question"), row("tell", "question"), named, row("gone", "form")]).contains("no dialog `Gone`"));
        assert_eq!(by_dialog(&entry("src/a.rs", "show", &[]), "fn show() {}").len(), 1, "no kinds to read");
        let read = |arms: &str| kinds_by_variant(&format!("fn kind(d: &D) -> Kind {{\n    match d {{ {arms} }}\n}}\n"));
        assert_eq!(read("a::Dialog::X => b::Kind::Form,").unwrap(), BTreeMap::from([("X".to_string(), "form".to_string())]));
        assert!(read("Dialog::X => Kind::Form, _ => Kind::Question,").unwrap_err().contains("`_` arm"));
        assert!(read("Dialog::X => other(d), Dialog::Y => Kind::Form,").unwrap_err().contains("plain"));
    }

    #[test]
    fn the_smallest_size_is_read_from_the_code() {
        assert_eq!(min_size("pub const MIN_SIZE: Vec2 = vec2(280.0, 160.0);\n").unwrap(), "280 × 160");
        assert!(min_size("const MIN: Vec2 = OTHER;").is_err());
    }

    #[test]
    fn the_table_is_made_from_the_list() {
        let list = r#"{"windows": [
            {"name": "Ask", "file": "f", "function": "a", "kind": "modal", "content": "question", "width": 380, "scrolls": false},
            {"name": "Scope", "file": "f", "function": "b", "kind": "modal", "content": "palette", "resizable": "width", "opens": "320", "least": "220", "at": "the top right"},
            {"name": "All", "file": "src/d.rs", "function": "c", "kind": "modal", "shows": [
                {"name": "view", "content": "form", "width": 380, "compactWidth": 700},
                {"name": "manager", "content": "content", "width": 920, "least": "560 × 360", "kept": "across restarts", "savedAs": "m"},
                {"name": "asked", "content": "form", "width": 420, "kept": "fixed"}]}]}"#;
        let table = table(&parse_list(list).unwrap(), "280 × 160");
        let rows: Vec<_> = table.lines().skip(2).collect();
        assert_eq!(
            rows,
            [
                "| Ask | question | no | 380 | – | the middle | fixed | no |",
                "| Scope | palette | width | 320 | 220 | the top right | until quit | yes |",
                "| `d.rs`: view | form | both | 380, 700 in Compact | 280 × 160 | the middle | until quit | yes |",
                "| `d.rs`: manager | content | both | 920 | 560 × 360 | the middle | across restarts | yes |",
                "| `d.rs`: asked | form | no | 420 | – | the middle | fixed | yes |",
            ]
        );
        let doc = format!("a\r\n{TABLE_START}\nan old row\n{TABLE_END}\nb\n");
        let new = with_table(&doc, &table).unwrap();
        assert!(new.contains("| Ask |") && !new.contains("an old row") && new.starts_with("a\n") && new.ends_with("\nb\n"), "{new}");
        assert_eq!(with_table(&new, &table).unwrap(), new, "writing it again changes nothing");
        assert!(with_table("no markers", &table).is_err());
    }

    #[test]
    fn the_repos_list_matches_the_ui_source() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        check(&root).unwrap();
    }
}
