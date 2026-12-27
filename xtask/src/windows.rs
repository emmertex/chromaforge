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
}

/// The calls that say where a window is.
const PLACES: [&str; 9] = ["drag_area", "anchor", "default_pos", "fixed_pos", "current_pos", "pivot", "movable", "default_rect", "fixed_rect"];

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
    pub kept: Option<String>,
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
        "| Window | Holds | Resizes | Opens at | Smallest | Size kept | Opens where | Place kept | Body scrolls |\n|---|---|---|---|---|---|---|---|---|\n",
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
            ("form" | "content", _) => "both",
            _ => "no",
        }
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
        let kept = match &self.kept {
            Some(k) => k.as_str(),
            None if moves => "until quit",
            None => "–",
        };
        let scrolls = if self.scrolls { "yes" } else { "no" };
        let at = self.at.as_deref().unwrap_or("the middle");
        let place = if self.content == "question" { "while open" } else { "until quit" };
        format!("| {} | {} | {} | {opens} | {least} | {kept} | {at} | {place} | {scrolls} |\n", name.replace('|', "\\|"), self.content, self.sides())
    }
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
        kept: text("kept")?,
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
    let mut open = false;
    for (i, line) in text.lines().enumerate() {
        let code = line.split("//").next().unwrap_or_default();
        if let Some(name) = fn_name(code) {
            function = Some(name);
            open = false;
        }
        if code.contains("Window::new(") {
            out.push(Site { file: file.to_string(), line: i + 1, function: function.clone(), ..Site::default() });
            open = true;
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
            out.extend(disagreement(s, e).map(|why| format!("{CRATE}/{}:{}: \"{}\": {why}", s.file, s.line, e.name)));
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

/// How the `kind(…)` of a window that shows several dialogs differs from its entry.
fn by_dialog(entry: &Entry, text: &str) -> Vec<String> {
    let at = |what: String| format!("{CRATE}/{}: {what}", entry.file);
    let kinds = match kinds_by_variant(text) {
        Ok(kinds) => kinds,
        Err(why) => return vec![at(why)],
    };
    let variant =
        |s: &Size| s.variant.clone().unwrap_or_else(|| s.name.get(..1).unwrap_or_default().to_uppercase() + s.name.get(1..).unwrap_or_default());
    let mut out = Vec::new();
    for (v, kind) in &kinds {
        match entry.shows.iter().find(|s| variant(s) == *v) {
            None if DRAWN_ELSEWHERE.contains(&v.as_str()) && entry.file.ends_with("panels/dialogs.rs") => {}
            None => out.push(at(format!("`{v}` isn't in the \"shows\" of \"{}\" ({LIST})", entry.name))),
            Some(s) if s.content != *kind => out.push(at(format!("`{v}` holds a {kind}, {LIST} says {}", s.content))),
            Some(_) => {}
        }
    }
    for s in entry.shows.iter().filter(|s| !kinds.contains_key(&variant(s))) {
        out.push(format!("{LIST}: \"{}\": no dialog `{}` in `kind(…)` of {}", s.name, variant(s), entry.file));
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
                {"name": "manager", "content": "content", "width": 920, "least": "560 × 360", "kept": "across starts"}]}]}"#;
        let table = table(&parse_list(list).unwrap(), "280 × 160");
        let rows: Vec<_> = table.lines().skip(2).collect();
        assert_eq!(
            rows,
            [
                "| Ask | question | no | 380 | – | – | the middle | while open | no |",
                "| Scope | palette | width | 320 | 220 | until quit | the top right | until quit | yes |",
                "| `d.rs`: view | form | both | 380, 700 in Compact | 280 × 160 | until quit | the middle | until quit | yes |",
                "| `d.rs`: manager | content | both | 920 | 560 × 360 | across starts | the middle | until quit | yes |",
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
