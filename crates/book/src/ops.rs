//! Book edits as JSON ops (`book.*`), shared by UI, control channel, MCP and CLI.
//!
//! [`apply`] runs one op and returns a JSON reply; it is atomic — an invalid result leaves the
//! book unchanged and the error says why. Pages: `"front"`, `"back"` or 1-based number; cells:
//! 0-based index.

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::auto::{AutoPreset, auto_layout, builtin_presets, clear_layout};
use crate::{
    Background, Book, BookCell, BookError, BookKind, BookPage, BookSize, CellContent, CoverType, MAX_PAGES, Padding, PageRef, PageText, PhotoText,
    Result, TextPreset, TypeStyle, templates,
};

/// Every op as `(id, label, params, keys)`: `params` is the text agents read, `keys` the
/// parameter names [`apply`] accepts (any other key is an error, so a misspelt one is not
/// silently ignored). An id outside this table is not an op, whatever [`run`] matches.
pub const OPS: &[(&str, &str, &str, &[&str])] = &[
    ("book.new", "New Book", "{name?, size?, kind?: pdf|jpeg, cover?: hardcover|softcover|none}", &["name", "size", "kind", "cover"]),
    ("book.get", "Book Document", "{} → the book JSON", &[]),
    (
        "book.settings",
        "Book Settings",
        "{name?, kind?, size?: smallSquare|standardLandscape|standardPortrait|largeLandscape|letter|a4|custom, width?, height? (in, custom), cover?, paper?, jpegQuality?, colorProfile?, resolution?, sharpening?: off|low|standard|high, bleed? (pt), textCodes?: 1 (the rules of books saved before) | 2}",
        &[
            "name",
            "kind",
            "size",
            "width",
            "height",
            "cover",
            "paper",
            "jpegQuality",
            "colorProfile",
            "resolution",
            "sharpening",
            "bleed",
            "textCodes",
        ],
    ),
    (
        "book.autoLayout",
        "Auto Layout",
        "{preset: name, photos: [id], custom?: {…} (a preset of your own)} (the UI passes the filmstrip's photos)",
        &["preset", "photos", "custom"],
    ),
    ("book.clearLayout", "Clear Layout", "{}", &[]),
    ("book.addPage", "Add Page", "{template?: id (default 1-margin), after?: page, blank?: bool}", &["template", "after", "blank"]),
    ("book.removePage", "Remove Page", "{page}", &["page"]),
    ("book.movePage", "Move Page", "{page, to}", &["page", "to"]),
    (
        "book.template",
        "Change Page Template",
        "{page, template}: the page's photos (with their captions) move to the new slots in order, typed text to the new text cells in order; zoom, pan and padding start over. The reply lists unplaced photos and droppedText (text cells with no new text cell)",
        &["page", "template"],
    ),
    ("book.place", "Place Photo", "{page, cell, photo: id | null}", &["page", "cell", "photo"]),
    ("book.swap", "Swap Photos", "{from: {page, cell}, to: {page, cell}}", &["from", "to"]),
    (
        "book.cell",
        "Cell Settings",
        "{page, cell, zoom? (1–10), pan? [x, y] (−1…1), fill?: bool, padding?: pt | {top, right, bottom, left}, linked?: bool}",
        &["page", "cell", "zoom", "pan", "fill", "padding", "linked"],
    ),
    ("book.text", "Set Cell Text", "{page, cell, text}", &["page", "cell", "text"]),
    (
        "book.photoText",
        "Photo Text",
        "{page, cell, enabled?: bool, text? (tokens like {Title}), position?: above|below|over, offset? (pt), style?: {…}}",
        &["page", "cell", "enabled", "text", "position", "offset", "style"],
    ),
    (
        "book.pageText",
        "Page Text",
        "{page, enabled?: bool, text?, position?: top|bottom, offset? (pt), style?: {…}}",
        &["page", "enabled", "text", "position", "offset", "style"],
    ),
    (
        "book.type",
        "Type",
        "{page, cell?, target: cell|photoText|pageText|numbers, preset?: name, style?: {font, style, size, opacity, color, tracking, baseline, leading, kerning, columns, gutter, align, valign, kerns: [{at, amount}]}, kern?: {at: character index, amount: 1/1000 em (0 removes)}, clearKerns?: bool}",
        &["page", "cell", "target", "preset", "style", "kern", "clearKerns"],
    ),
    ("book.textPreset", "Text Style Preset", "{name, style?: {…} (save), delete?: bool}", &["name", "style", "delete"]),
    (
        "book.background",
        "Background",
        "{page? (else the book), applyToAll?: bool, color?: [r,g,b], photo?: id|null, photoOpacity?, graphic?: none|frame|corners|band|lines, graphicColor?, graphicOpacity?, clear?: bool}",
        &["page", "applyToAll", "color", "photo", "photoOpacity", "graphic", "graphicColor", "graphicOpacity", "clear"],
    ),
    ("book.guides", "Guides", "{show?, bleed?, textSafe?, photoCells?, fillerText?}", &["show", "bleed", "textSafe", "photoCells", "fillerText"]),
    (
        "book.pageNumbers",
        "Page Numbers",
        "{show?, position?: topCorner|topCenter|bottomCorner|bottomCenter|side, offset?, style?, page?, hide?: bool, applyToAll?: bool}",
        &["show", "position", "offset", "style", "page", "hide", "applyToAll"],
    ),
    ("book.favorite", "Favorite Template", "{template, on?: bool}", &["template", "on"]),
    ("book.templates", "Page Templates", "{} → [{id, name, group, photos, text, favorite}]", &[]),
    ("book.presets", "Auto Layout Presets", "{} → [name]", &[]),
];

fn bad(s: impl Into<String>) -> BookError {
    BookError::Bad(s.into())
}

/// `t` with the keys of `patch` replaced. A key `t` does not have is an error (a misspelt one
/// would otherwise be dropped and the op report success); `optional` names keys `t` leaves out of
/// its JSON while empty.
fn merge<T: Serialize + DeserializeOwned>(t: &T, patch: &Value, optional: &[&str]) -> Result<T> {
    let mut v = serde_json::to_value(t).map_err(|e| BookError::Json(e.to_string()))?;
    let (Some(o), Some(p)) = (v.as_object_mut(), patch.as_object()) else { return Err(bad("expected an object")) };
    for (k, x) in p {
        if !o.contains_key(k) && !optional.contains(&k.as_str()) {
            let mut known: Vec<&str> = o.keys().map(String::as_str).chain(optional.iter().copied()).collect();
            known.sort_unstable();
            return Err(bad(format!("unknown field \"{k}\" (expected: {})", known.join(", "))));
        }
        o.insert(k.clone(), x.clone());
    }
    serde_json::from_value(v).map_err(|e| bad(e.to_string()))
}

/// [`merge`] for a type style (its `kerns` are left out of the JSON while there are none).
fn merge_style(t: &TypeStyle, patch: &Value) -> Result<TypeStyle> {
    merge(t, patch, &["kerns"])
}

fn enum_of<T: DeserializeOwned>(v: &Value, what: &str) -> Result<T> {
    serde_json::from_value(v.clone()).map_err(|_| bad(format!("invalid {what}: {v}")))
}

fn page_ref(p: &Value, key: &str) -> Result<PageRef> {
    let v = p.get(key).ok_or_else(|| bad(format!("missing {key}")))?;
    PageRef::parse(v).ok_or_else(|| bad(format!("invalid page: {v}")))
}

fn index(p: &Value, key: &str) -> Result<usize> {
    p.get(key).and_then(Value::as_u64).and_then(|n| usize::try_from(n).ok()).ok_or_else(|| bad(format!("missing or invalid {key}")))
}

/// A present, non-null parameter (`null` reads as not given).
fn given<'a>(p: &'a Value, key: &str) -> Option<&'a Value> {
    p.get(key).filter(|v| !v.is_null())
}

/// An optional number; a value of another type is an error, not "not given".
fn f32_of(p: &Value, key: &str) -> Result<Option<f32>> {
    let Some(v) = given(p, key) else { return Ok(None) };
    v.as_f64().map(|x| x as f32).filter(|x| x.is_finite()).map(Some).ok_or_else(|| bad(format!("{key} must be a number")))
}

/// An optional string; a value of another type is an error.
fn str_of<'a>(p: &'a Value, key: &str) -> Result<Option<&'a str>> {
    let Some(v) = given(p, key) else { return Ok(None) };
    v.as_str().map(Some).ok_or_else(|| bad(format!("{key} must be text")))
}

/// An optional flag; a value of another type is an error (`"false"` is not `false`).
fn bool_of(p: &Value, key: &str) -> Result<Option<bool>> {
    let Some(v) = given(p, key) else { return Ok(None) };
    v.as_bool().map(Some).ok_or_else(|| bad(format!("{key} must be true or false")))
}

fn color_of(v: &Value) -> Result<[u8; 3]> {
    if let Some(s) = v.as_str() {
        return lcc_color::Rgb8::from_hex(s.trim()).map(|c| [c.0, c.1, c.2]).ok_or_else(|| bad(format!("invalid colour: {s}")));
    }
    enum_of(v, "colour")
}

fn page_mut(book: &mut Book, r: PageRef) -> Result<&mut BookPage> {
    book.page_mut(r).ok_or_else(|| bad(format!("no {}", r.label())))
}

fn cell_mut<'a>(book: &'a mut Book, p: &Value) -> Result<&'a mut BookCell> {
    let r = page_ref(p, "page")?;
    let i = index(p, "cell")?;
    page_mut(book, r)?.cells.get_mut(i).ok_or_else(|| bad(format!("no cell {i} on {}", r.label())))
}

fn slot_photo<'a>(book: &'a mut Book, p: &Value) -> Result<&'a mut Option<String>> {
    match &mut cell_mut(book, p)?.content {
        CellContent::Photo { photo, .. } => Ok(photo),
        CellContent::Text { .. } => Err(bad("that cell holds text")),
    }
}

/// Run one `book.*` op on `book`; ids outside [`OPS`], parameters not listed for the op and
/// parameters of the wrong type are errors.
pub fn apply(book: &mut Book, id: &str, p: &Value) -> Result<Value> {
    let Some(op) = OPS.iter().find(|o| o.0 == id) else { return Err(bad(format!("unknown book operation: {id}"))) };
    let none = json!({});
    let p = if p.is_null() { &none } else { p };
    check_keys(id, op.3, p)?;
    let before = book.clone();
    let r = run(book, id, p).and_then(|v| book.validate().map(|_| v));
    if r.is_err() {
        *book = before;
    }
    r
}

/// Every key of `p` is one of `allowed`.
fn check_keys(what: &str, allowed: &[&str], p: &Value) -> Result<()> {
    let Some(o) = p.as_object() else { return Err(bad(format!("{what}: the parameters must be an object"))) };
    match o.keys().find(|k| !allowed.contains(&k.as_str())) {
        None => Ok(()),
        Some(k) if allowed.is_empty() => Err(bad(format!("{what}: unknown parameter \"{k}\" (it takes none)"))),
        Some(k) => Err(bad(format!("{what}: unknown parameter \"{k}\" (expected: {})", allowed.join(", ")))),
    }
}

/// `{page, cell}` of a swap side: the page and cell index, after the same checks as any cell.
fn side(book: &Book, v: &Value, what: &str) -> Result<(PageRef, usize)> {
    check_keys(what, &["page", "cell"], v)?;
    let (r, i) = (page_ref(v, "page")?, index(v, "cell")?);
    let cells = book.page(r).ok_or_else(|| bad(format!("no {}", r.label())))?.cells.len();
    if i >= cells {
        return Err(bad(format!("no cell {i} on {}", r.label())));
    }
    Ok((r, i))
}

fn run(book: &mut Book, id: &str, p: &Value) -> Result<Value> {
    match id {
        "book.new" => {
            *book = Book::default();
            if let Some(n) = str_of(p, "name")? {
                book.name = n.into();
            }
            if let Some(s) = str_of(p, "size")? {
                book.settings.size = BookSize::parse(s).ok_or_else(|| bad(format!("unknown size: {s}")))?;
            }
            if let Some(k) = given(p, "kind") {
                book.settings.kind = enum_of::<BookKind>(k, "kind")?;
            }
            if let Some(c) = given(p, "cover") {
                book.settings.cover = enum_of::<CoverType>(c, "cover")?;
            }
            Ok(json!({"name": book.name}))
        }
        "book.get" => serde_json::to_value(&*book).map_err(|e| BookError::Json(e.to_string())),
        "book.settings" => {
            let s = &mut book.settings;
            if let Some(n) = str_of(p, "name")? {
                book.name = n.into();
            }
            if let Some(v) = given(p, "kind") {
                s.kind = enum_of(v, "kind")?;
            }
            let (width, height) = (f32_of(p, "width")?, f32_of(p, "height")?);
            if let Some(v) = str_of(p, "size")? {
                s.size = if v.eq_ignore_ascii_case("custom") {
                    let cur = s.size.points();
                    BookSize::Custom { w: width.unwrap_or(cur.w / 72.0), h: height.unwrap_or(cur.h / 72.0) }
                } else if width.is_some() || height.is_some() {
                    return Err(bad("width and height apply to size: custom"));
                } else {
                    BookSize::parse(v).ok_or_else(|| bad(format!("unknown size: {v}")))?
                };
            } else if let BookSize::Custom { w, h } = s.size {
                s.size = BookSize::Custom { w: width.unwrap_or(w), h: height.unwrap_or(h) };
            } else if width.is_some() || height.is_some() {
                return Err(bad("width and height apply to a custom size (size: custom)"));
            }
            if let Some(v) = given(p, "cover") {
                s.cover = enum_of(v, "cover")?;
            }
            if let Some(v) = str_of(p, "paper")? {
                s.paper = v.into();
            }
            if let Some(v) = given(p, "jpegQuality") {
                s.jpeg_quality = v.as_u64().and_then(|q| u8::try_from(q).ok()).ok_or_else(|| bad("jpegQuality must be 1–100"))?;
            }
            if let Some(v) = str_of(p, "colorProfile")? {
                s.color_profile = v.into();
            }
            if let Some(v) = given(p, "resolution") {
                s.resolution = v.as_u64().and_then(|q| u32::try_from(q).ok()).ok_or_else(|| bad("resolution must be 72–600"))?;
            }
            if let Some(v) = given(p, "sharpening") {
                s.sharpening = enum_of(v, "sharpening")?;
            }
            if let Some(v) = f32_of(p, "bleed")? {
                s.bleed = v;
            }
            if let Some(v) = given(p, "textCodes") {
                book.text_codes = match v.as_u64() {
                    Some(1) => lcc_layout::tokens::TextCodes::EARLIER,
                    Some(2) => lcc_layout::tokens::TextCodes::CURRENT,
                    _ => return Err(bad("textCodes must be 1 or 2")),
                };
            }
            serde_json::to_value(&book.settings).map_err(|e| BookError::Json(e.to_string()))
        }
        "book.autoLayout" => {
            let name = str_of(p, "preset")?.unwrap_or("One Photo Per Page");
            let preset: AutoPreset = match given(p, "custom") {
                Some(c) => enum_of(c, "custom preset")?,
                None => crate::auto::preset(name).ok_or_else(|| bad(format!("unknown preset: {name}")))?,
            };
            let photos: Vec<String> = p
                .get("photos")
                .and_then(Value::as_array)
                .ok_or_else(|| bad("missing photos"))?
                .iter()
                .map(|v| v.as_str().map(str::to_string).or_else(|| v.as_u64().map(|n| n.to_string())))
                .collect::<Option<_>>()
                .ok_or_else(|| bad("photos must be ids"))?;
            let n = auto_layout(book, &photos, &preset)?;
            Ok(json!({"pages": n, "photos": photos.len()}))
        }
        "book.clearLayout" => {
            clear_layout(book);
            Ok(json!({"pages": 0}))
        }
        "book.addPage" => {
            if book.pages.len() >= MAX_PAGES {
                return Err(bad(format!("a book has at most {MAX_PAGES} pages")));
            }
            let tid = if bool_of(p, "blank")? == Some(true) { "blank" } else { str_of(p, "template")?.unwrap_or("1-margin") };
            let page = templates::page(tid).ok_or_else(|| bad(format!("unknown template: {tid}")))?;
            let at = match given(p, "after").map(PageRef::parse) {
                None => book.pages.len(),
                Some(Some(PageRef::Page(i))) if i < book.pages.len() => i + 1,
                Some(Some(PageRef::Front)) => 0,
                Some(_) => return Err(bad("after must be an existing page")),
            };
            book.pages.insert(at, page);
            Ok(json!({"page": at + 1, "pages": book.pages.len()}))
        }
        "book.removePage" => match page_ref(p, "page")? {
            PageRef::Page(i) if i < book.pages.len() => {
                book.pages.remove(i);
                Ok(json!({"pages": book.pages.len()}))
            }
            r => Err(bad(format!("can't remove {}", r.label()))),
        },
        "book.movePage" => match (page_ref(p, "page")?, page_ref(p, "to")?) {
            (PageRef::Page(a), PageRef::Page(b)) if a < book.pages.len() && b < book.pages.len() => {
                let pg = book.pages.remove(a);
                book.pages.insert(b, pg);
                Ok(json!({"page": b + 1}))
            }
            _ => Err(bad("page and to must be existing pages")),
        },
        "book.template" => {
            let r = page_ref(p, "page")?;
            let tid = str_of(p, "template")?.ok_or_else(|| bad("missing template"))?;
            let mut fresh = templates::page(tid).ok_or_else(|| bad(format!("unknown template: {tid}")))?;
            let old = page_mut(book, r)?;
            // what the old page holds that the new one can take: its photos (each with its caption)
            // and its typed text, both in cell order
            let mut photos = Vec::new();
            let mut texts = Vec::new();
            for c in &old.cells {
                match &c.content {
                    CellContent::Photo { photo: Some(id), text, .. } => photos.push((id.clone(), text.clone())),
                    CellContent::Text { text, .. } if !text.trim().is_empty() => texts.push(text.clone()),
                    _ => {}
                }
            }
            let (mut photos, mut texts) = (photos.into_iter(), texts.into_iter());
            for c in &mut fresh.cells {
                match &mut c.content {
                    CellContent::Photo { photo, text, .. } => {
                        if let Some((id, caption)) = photos.next() {
                            *photo = Some(id);
                            *text = caption;
                        }
                    }
                    CellContent::Text { text, .. } => {
                        if let Some(t) = texts.next() {
                            *text = t;
                        }
                    }
                }
            }
            fresh.text = old.text.take();
            fresh.background = old.background.take();
            fresh.hide_number = old.hide_number;
            let left: Vec<String> = photos.map(|(id, _)| id).collect();
            let dropped_text = texts.count();
            *old = fresh;
            Ok(json!({"template": tid, "unplaced": left, "droppedText": dropped_text}))
        }
        "book.place" => {
            let photo = match p.get("photo") {
                None => return Err(bad("missing photo (an id, or null to empty the cell)")),
                Some(Value::Null) => None,
                Some(Value::String(s)) => Some(s.clone()),
                Some(v) => Some(v.as_u64().ok_or_else(|| bad("photo must be an id"))?.to_string()),
            };
            *slot_photo(book, p)? = photo.clone();
            Ok(json!({"photo": photo}))
        }
        "book.swap" => {
            let (a, b) = (p.get("from").ok_or_else(|| bad("missing from"))?, p.get("to").ok_or_else(|| bad("missing to"))?);
            let (ka, kb) = (side(book, a, "from")?, side(book, b, "to")?);
            if ka == kb {
                // a cell with itself: nothing to swap (reading and writing one slot would empty it)
                let same = slot_photo(book, a)?.clone();
                return Ok(json!({"from": same, "to": same}));
            }
            let pa = slot_photo(book, a)?.take();
            let pb = std::mem::replace(slot_photo(book, b)?, pa.clone());
            *slot_photo(book, a)? = pb.clone();
            Ok(json!({"from": pb, "to": pa}))
        }
        "book.cell" => {
            let (zoom_in, fill_in, linked_in) = (f32_of(p, "zoom")?, bool_of(p, "fill")?, bool_of(p, "linked")?);
            if given(p, "padding").is_some_and(|v| v.as_f64().is_none() && !v.is_object()) {
                return Err(bad("padding must be a number or {top, right, bottom, left}"));
            }
            let c = cell_mut(book, p)?;
            if let Some(v) = given(p, "padding") {
                c.padding = match v.as_f64() {
                    Some(x) => Padding::all(x as f32),
                    None => Padding { linked: false, ..merge(&c.padding, v, &[])? },
                };
            }
            if let Some(l) = linked_in {
                c.padding.linked = l;
                if l {
                    c.padding = Padding::all(c.padding.top);
                }
            }
            if let CellContent::Photo { zoom, pan, fill, .. } = &mut c.content {
                if let Some(z) = zoom_in {
                    *zoom = z;
                }
                if let Some(v) = given(p, "pan") {
                    *pan = enum_of(v, "pan")?;
                }
                if let Some(f) = fill_in {
                    *fill = f;
                }
            } else if given(p, "zoom").is_some() || given(p, "pan").is_some() {
                return Err(bad("zoom and pan apply to photo cells"));
            }
            serde_json::to_value(&*c).map_err(|e| BookError::Json(e.to_string()))
        }
        "book.text" => {
            let t = str_of(p, "text")?.ok_or_else(|| bad("missing text"))?.to_string();
            match &mut cell_mut(book, p)?.content {
                CellContent::Text { text, style } => {
                    style.remap_kerns(text, &t);
                    *text = t;
                }
                CellContent::Photo { .. } => return Err(bad("that cell holds a photo (use book.photoText)")),
            }
            Ok(json!({}))
        }
        "book.photoText" => {
            let enabled = bool_of(p, "enabled")?;
            let c = cell_mut(book, p)?;
            let CellContent::Photo { text, .. } = &mut c.content else { return Err(bad("that cell holds text")) };
            if enabled == Some(false) {
                *text = None;
                return Ok(json!({"enabled": false}));
            }
            let old = text.take().unwrap_or_default();
            let mut patch = p.clone();
            let mut style_patch = None;
            if let Some(o) = patch.as_object_mut() {
                for k in ["page", "cell", "enabled"] {
                    o.remove(k);
                }
                style_patch = o.remove("style");
            }
            let mut t: PhotoText = merge(&old, &patch, &[])?;
            t.style.remap_kerns(&old.text, &t.text);
            if let Some(s) = style_patch {
                t.style = merge_style(&t.style, &s)?;
            }
            *text = Some(t.clone());
            serde_json::to_value(t).map_err(|e| BookError::Json(e.to_string()))
        }
        "book.pageText" => {
            let enabled = bool_of(p, "enabled")?;
            let pg = page_mut(book, page_ref(p, "page")?)?;
            if enabled == Some(false) {
                pg.text = None;
                return Ok(json!({"enabled": false}));
            }
            let old = pg.text.take().unwrap_or_default();
            let mut patch = p.clone();
            let mut style_patch = None;
            if let Some(o) = patch.as_object_mut() {
                for k in ["page", "enabled"] {
                    o.remove(k);
                }
                style_patch = o.remove("style");
            }
            let mut t: PageText = merge(&old, &patch, &[])?;
            t.style.remap_kerns(&old.text, &t.text);
            if let Some(s) = style_patch {
                t.style = merge_style(&t.style, &s)?;
            }
            pg.text = Some(t.clone());
            serde_json::to_value(t).map_err(|e| BookError::Json(e.to_string()))
        }
        "book.type" => {
            let base = match str_of(p, "preset")? {
                Some(n) => Some(crate::text::find_preset(book, n).ok_or_else(|| bad(format!("unknown text preset: {n}")))?),
                None => None,
            };
            let target = str_of(p, "target")?.unwrap_or("cell");
            let clear_kerns = bool_of(p, "clearKerns")? == Some(true);
            let kern = match given(p, "kern") {
                Some(k) => {
                    check_keys("kern", &["at", "amount"], k)?;
                    let at = k.get("at").and_then(Value::as_u64).and_then(|v| u32::try_from(v).ok()).ok_or_else(|| bad("kern.at must be a character index"))?;
                    let amount = k.get("amount").and_then(Value::as_f64).ok_or_else(|| bad("kern.amount must be a number (1/1000 em)"))?;
                    Some((at, amount as f32))
                }
                None => None,
            };
            let style: &mut TypeStyle = match target {
                "numbers" => &mut book.numbers.style,
                "pageText" => &mut page_mut(book, page_ref(p, "page")?)?.text.get_or_insert_with(PageText::default).style,
                "photoText" => match &mut cell_mut(book, p)?.content {
                    CellContent::Photo { text, .. } => &mut text.get_or_insert_with(PhotoText::default).style,
                    CellContent::Text { .. } => return Err(bad("that cell holds text (target cell)")),
                },
                "cell" => match &mut cell_mut(book, p)?.content {
                    CellContent::Text { style, .. } => style,
                    CellContent::Photo { text, .. } => &mut text.get_or_insert_with(PhotoText::default).style,
                },
                t => return Err(bad(format!("unknown target: {t}"))),
            };
            // a preset sets the look; the text's manual kerns stay
            if let Some(b) = base {
                *style = TypeStyle { kerns: std::mem::take(&mut style.kerns), ..b };
            }
            if let Some(s) = given(p, "style") {
                *style = merge_style(style, s)?;
            }
            if let Some((at, amount)) = kern {
                style.set_kern(at, amount)?;
            }
            if clear_kerns {
                style.kerns.clear();
            }
            style.validate()?;
            serde_json::to_value(&*style).map_err(|e| BookError::Json(e.to_string()))
        }
        "book.textPreset" => {
            let name = str_of(p, "name")?.filter(|n| !n.trim().is_empty()).ok_or_else(|| bad("missing name"))?.to_string();
            let delete = bool_of(p, "delete")? == Some(true);
            book.text_presets.retain(|x| !x.name.eq_ignore_ascii_case(&name));
            if delete {
                return Ok(json!({"deleted": name}));
            }
            let style: TypeStyle = match given(p, "style") {
                Some(s) => TypeStyle { kerns: Vec::new(), ..merge_style(&TypeStyle::default(), s)? },
                None => return Err(bad("missing style")),
            };
            style.validate()?;
            book.text_presets.push(TextPreset { name: name.clone(), style });
            Ok(json!({"saved": name}))
        }
        "book.background" => {
            let page = given(p, "page").map(|v| PageRef::parse(v).ok_or_else(|| bad(format!("invalid page: {v}")))).transpose()?;
            let apply_all = bool_of(p, "applyToAll")? == Some(true);
            if bool_of(p, "clear")? == Some(true) {
                if let Some(r) = page {
                    page_mut(book, r)?.background = None;
                } else {
                    book.background = Background::default();
                }
                return Ok(json!({"cleared": true}));
            }
            let mut bg = match page {
                Some(r) => book.page(r).ok_or_else(|| bad(format!("no {}", r.label())))?.background.clone().unwrap_or_else(|| book.background.clone()),
                None => book.background.clone(),
            };
            if let Some(v) = given(p, "color") {
                bg.color = color_of(v)?;
            }
            if let Some(v) = p.get("photo") {
                bg.photo = match v {
                    Value::Null => None,
                    Value::String(s) => Some(s.clone()),
                    v => Some(v.as_u64().ok_or_else(|| bad("photo must be an id"))?.to_string()),
                };
            }
            if let Some(v) = f32_of(p, "photoOpacity")? {
                bg.photo_opacity = v;
            }
            if let Some(v) = given(p, "graphic") {
                bg.graphic = enum_of(v, "graphic")?;
            }
            if let Some(v) = given(p, "graphicColor") {
                bg.graphic_color = color_of(v)?;
            }
            if let Some(v) = f32_of(p, "graphicOpacity")? {
                bg.graphic_opacity = v;
            }
            if apply_all || page.is_none() {
                book.background = bg.clone();
                if apply_all {
                    for pg in book.pages.iter_mut().chain([&mut book.front, &mut book.back]) {
                        pg.background = None;
                    }
                }
            } else if let Some(r) = page {
                page_mut(book, r)?.background = Some(bg.clone());
            }
            serde_json::to_value(bg).map_err(|e| BookError::Json(e.to_string()))
        }
        "book.guides" => {
            let g = &mut book.guides;
            for (k, f) in [("show", &mut g.show), ("bleed", &mut g.bleed), ("textSafe", &mut g.text_safe), ("photoCells", &mut g.photo_cells), ("fillerText", &mut g.filler_text)]
            {
                if let Some(v) = bool_of(p, k)? {
                    *f = v;
                }
            }
            serde_json::to_value(*g).map_err(|e| BookError::Json(e.to_string()))
        }
        "book.pageNumbers" => {
            let (show, hide, apply_all, offset) = (bool_of(p, "show")?, bool_of(p, "hide")?, bool_of(p, "applyToAll")? == Some(true), f32_of(p, "offset")?);
            let n = &mut book.numbers;
            if let Some(v) = show {
                n.show = v;
            }
            if let Some(v) = given(p, "position") {
                n.position = enum_of(v, "position")?;
            }
            if let Some(v) = offset {
                n.offset = v;
            }
            if let Some(s) = given(p, "style") {
                n.style = merge_style(&n.style, s)?;
            }
            if let Some(h) = hide {
                page_mut(book, page_ref(p, "page")?)?.hide_number = h;
            }
            if apply_all {
                book.numbers.show = true;
                book.pages.iter_mut().for_each(|pg| pg.hide_number = false);
            }
            serde_json::to_value(&book.numbers).map_err(|e| BookError::Json(e.to_string()))
        }
        "book.favorite" => {
            let t = str_of(p, "template")?.ok_or_else(|| bad("missing template"))?;
            if templates::find(t).is_none() {
                return Err(bad(format!("unknown template: {t}")));
            }
            let on = bool_of(p, "on")?.unwrap_or(!book.favorites.iter().any(|f| f == t));
            book.favorites.retain(|f| f != t);
            if on {
                book.favorites.push(t.into());
            }
            Ok(json!({"template": t, "favorite": on}))
        }
        "book.templates" => Ok(Value::Array(
            templates::builtin()
                .iter()
                .map(|t| json!({"id": t.id, "name": t.name, "group": t.group.label(), "photos": t.photos(), "text": t.text, "favorite": book.favorites.iter().any(|f| f == t.id)}))
                .collect(),
        )),
        "book.presets" => Ok(json!(builtin_presets().into_iter().map(|p| p.name).collect::<Vec<_>>())),
        _ => Err(bad(format!("unknown book operation: {id}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A book saved without the text-code rules number keeps the earlier rules, through its layout and back; a new
    /// one has the current rules, and `book.settings` switches between them.
    #[test]
    fn a_saved_book_keeps_its_text_code_rules() {
        use crate::layoutdoc::{carried_text_codes, restore, to_layout};
        use lcc_layout::tokens::TextCodes;
        let mut book = b();
        assert_eq!(book.text_codes, TextCodes::CURRENT);
        let mut json = serde_json::to_value(&book).unwrap();
        json.as_object_mut().unwrap().remove("textCodes").unwrap();
        let old: Book = serde_json::from_value(json).unwrap();
        assert_eq!(old.text_codes, TextCodes::EARLIER);
        for b in [&book, &old] {
            let doc = to_layout(b);
            assert_eq!((doc.text_codes, carried_text_codes(&doc)), (b.text_codes, Some(b.text_codes)));
            assert_eq!(restore(&doc, "x").unwrap().book.text_codes, b.text_codes);
        }
        // cells with no book in them say what they said
        let mut bare = to_layout(&book);
        bare.settings = None;
        assert_eq!(restore(&bare, "x").unwrap().book.text_codes, TextCodes::EARLIER);
        apply(&mut book, "book.settings", &json!({"textCodes": 1})).unwrap();
        assert_eq!(book.text_codes, TextCodes::EARLIER);
        apply(&mut book, "book.settings", &json!({"textCodes": 2})).unwrap();
        assert_eq!(book.text_codes, TextCodes::CURRENT);
        for bad in [json!(0), json!(3), json!("2"), json!(-1), json!(2.5)] {
            assert!(apply(&mut book, "book.settings", &json!({"textCodes": bad})).is_err(), "{bad}");
        }
    }

    fn b() -> Book {
        let mut b = Book::default();
        apply(&mut b, "book.autoLayout", &json!({"preset": "Two Per Page", "photos": ["1", "2", "3", 4]})).unwrap();
        b
    }

    fn photo(book: &Book, page: usize, cell: usize) -> Option<String> {
        book.pages[page].cells[cell].photo_id().map(str::to_string)
    }

    fn photo_cell(book: &Book, page: usize, cell: usize) -> (f32, [f32; 2], bool) {
        match &book.pages[page].cells[cell].content {
            CellContent::Photo { zoom, pan, fill, .. } => (*zoom, *pan, *fill),
            CellContent::Text { .. } => panic!("not a photo cell"),
        }
    }

    #[test]
    fn every_op_is_listed_and_runs() {
        let mut book = b();
        assert_eq!(book.pages.len(), 2);
        let calls = [
            (
                "book.settings",
                json!({"size": "a4", "cover": "softcover", "paper": "Lustre", "jpegQuality": 80, "resolution": 300, "sharpening": "high"}),
            ),
            ("book.settings", json!({"size": "custom", "width": 9, "height": 6})),
            ("book.addPage", json!({"template": "4-grid", "after": 1})),
            ("book.addPage", json!({"blank": true})),
            ("book.movePage", json!({"page": 4, "to": 1})),
            ("book.removePage", json!({"page": 1})),
            ("book.template", json!({"page": 1, "template": "1-caption"})),
            ("book.place", json!({"page": 2, "cell": 0, "photo": 9})),
            ("book.swap", json!({"from": {"page": 1, "cell": 0}, "to": {"page": 2, "cell": 0}})),
            ("book.cell", json!({"page": 1, "cell": 0, "zoom": 2, "pan": [0.5, -0.5], "padding": 6, "fill": false})),
            ("book.cell", json!({"page": 1, "cell": 0, "padding": {"top": 2}})),
            ("book.text", json!({"page": 1, "cell": 1, "text": "Hello {Title}"})),
            ("book.photoText", json!({"page": 1, "cell": 0, "text": "{Filename}", "position": "above", "style": {"size": 8}})),
            ("book.pageText", json!({"page": 1, "text": "Chapter one", "position": "top"})),
            ("book.type", json!({"page": 1, "cell": 1, "style": {"columns": 2, "tracking": 50, "color": [10, 20, 30], "align": "justify"}})),
            ("book.type", json!({"page": 1, "cell": 1, "preset": "Title"})),
            ("book.type", json!({"target": "numbers", "style": {"size": 7}})),
            ("book.textPreset", json!({"name": "Mine", "style": {"size": 14}})),
            ("book.type", json!({"target": "pageText", "page": 1, "preset": "mine"})),
            ("book.background", json!({"color": "#f0e8d8", "graphic": "frame"})),
            ("book.background", json!({"page": 2, "photo": "1", "photoOpacity": 0.2})),
            ("book.background", json!({"page": 2, "clear": true})),
            ("book.guides", json!({"bleed": false, "fillerText": false})),
            ("book.pageNumbers", json!({"show": true, "position": "bottomCenter"})),
            ("book.pageNumbers", json!({"page": 2, "hide": true})),
            ("book.favorite", json!({"template": "4-grid"})),
            ("book.templates", json!({})),
            ("book.presets", json!({})),
            ("book.get", json!({})),
            ("book.autoLayout", json!({"preset": "Grid of Four", "photos": ["1", "2"]})),
            ("book.clearLayout", json!({})),
            ("book.new", json!({"size": "smallSquare", "kind": "jpeg", "cover": "none"})),
        ];
        for (id, p) in calls {
            assert!(OPS.iter().any(|o| o.0 == id), "{id} not listed");
            apply(&mut book, id, &p).unwrap_or_else(|e| panic!("{id}: {e}"));
        }
        assert_eq!(book.settings.size, BookSize::SmallSquare);
        assert_eq!(book.settings.kind, BookKind::Jpeg);
        assert_eq!(book.settings.cover, CoverType::None);
        let json = book.to_json().unwrap();
        assert_eq!(Book::from_json(&json).unwrap(), book);
    }

    #[test]
    fn the_op_table_and_the_dispatch_agree() {
        let mut seen = std::collections::HashSet::new();
        for (id, label, doc, keys) in OPS {
            assert!(seen.insert(*id), "{id} listed twice");
            assert!(id.starts_with("book.") && !label.is_empty(), "{id}");
            for k in *keys {
                assert!(doc.contains(k), "{id}: key {k} is accepted but not documented in its params text");
            }
            // every listed op has a dispatch arm (whatever it thinks of empty parameters)
            let mut book = b();
            if let Err(e) = run(&mut book, id, &json!({})) {
                assert!(!e.to_string().starts_with("unknown book operation"), "{id} is listed but run() has no arm for it");
            }
        }
        // an op `run` might still match but the table lacks (or never had) is not an op
        let mut book = b();
        for id in ["book.nope", "book.select", "book.undo", ""] {
            let e = apply(&mut book, id, &json!({})).unwrap_err().to_string();
            assert!(e.starts_with("unknown book operation"), "{id}: {e}");
        }
    }

    #[test]
    fn op_results_are_the_ones_asked_for() {
        let mut book = b();
        // book.cell: zoom, pan, fill and padding each land on the cell
        apply(&mut book, "book.cell", &json!({"page": 1, "cell": 0, "zoom": 2.5, "pan": [0.5, -0.5], "fill": false, "padding": 6})).unwrap();
        assert_eq!(photo_cell(&book, 0, 0), (2.5, [0.5, -0.5], false));
        assert_eq!(book.pages[0].cells[0].padding, Padding::all(6.0));
        apply(&mut book, "book.cell", &json!({"page": 1, "cell": 0, "padding": {"top": 2}})).unwrap();
        assert_eq!(
            (book.pages[0].cells[0].padding.top, book.pages[0].cells[0].padding.left, book.pages[0].cells[0].padding.linked),
            (2.0, 6.0, false)
        );
        // an explicit null is "not given", not a value
        apply(&mut book, "book.cell", &json!({"page": 1, "cell": 0, "zoom": null})).unwrap();
        assert_eq!(photo_cell(&book, 0, 0).0, 2.5);
        // book.movePage: the moved page lands at the target index, the others keep their order
        let ids: Vec<_> = (0..2).map(|i| photo(&book, i, 0)).collect();
        apply(&mut book, "book.addPage", &json!({"blank": true})).unwrap();
        apply(&mut book, "book.movePage", &json!({"page": 3, "to": 1})).unwrap();
        assert!(book.pages[0].cells.is_empty(), "the blank page moved to the front");
        assert_eq!((photo(&book, 1, 0), photo(&book, 2, 0)), (ids[0].clone(), ids[1].clone()));
        let r = apply(&mut book, "book.movePage", &json!({"page": 2, "to": 2})).unwrap();
        assert_eq!((r["page"].as_u64(), photo(&book, 1, 0)), (Some(2), ids[0].clone()));
        // book.favorite: on/off are set, absent toggles
        apply(&mut book, "book.favorite", &json!({"template": "4-grid", "on": true})).unwrap();
        apply(&mut book, "book.favorite", &json!({"template": "4-grid", "on": true})).unwrap();
        assert_eq!(book.favorites, ["4-grid"]);
        apply(&mut book, "book.favorite", &json!({"template": "4-grid", "on": false})).unwrap();
        assert!(book.favorites.is_empty());
        apply(&mut book, "book.favorite", &json!({"template": "4-grid"})).unwrap();
        assert_eq!(book.favorites, ["4-grid"]);
        apply(&mut book, "book.favorite", &json!({"template": "4-grid"})).unwrap();
        assert!(book.favorites.is_empty());
        // book.place: an id, then null empties the slot
        apply(&mut book, "book.place", &json!({"page": 2, "cell": 0, "photo": 42})).unwrap();
        assert_eq!(photo(&book, 1, 0).as_deref(), Some("42"));
        apply(&mut book, "book.place", &json!({"page": 2, "cell": 0, "photo": null})).unwrap();
        assert_eq!(photo(&book, 1, 0), None);
        // book.pageNumbers: hide marks one page, applyToAll shows numbers and unhides every page
        apply(&mut book, "book.pageNumbers", &json!({"page": 2, "hide": true})).unwrap();
        assert!(book.pages[1].hide_number && !book.numbers.show);
        apply(&mut book, "book.pageNumbers", &json!({"applyToAll": true})).unwrap();
        assert!(book.numbers.show && book.pages.iter().all(|p| !p.hide_number));
        // book.background: one page, then the whole book (which also drops page overrides)
        apply(&mut book, "book.background", &json!({"page": 2, "color": "#102030"})).unwrap();
        assert_eq!(book.pages[1].background.as_ref().map(|b| b.color), Some([0x10, 0x20, 0x30]));
        assert_eq!(book.background.color, [255, 255, 255]);
        apply(&mut book, "book.background", &json!({"color": "#aabbcc"})).unwrap();
        assert_eq!(book.background.color, [0xaa, 0xbb, 0xcc]);
        assert!(book.pages[1].background.is_some(), "without applyToAll a page override stays");
        apply(&mut book, "book.background", &json!({"photoOpacity": 0.5, "applyToAll": true})).unwrap();
        assert!(book.pages.iter().all(|p| p.background.is_none()) && book.background.photo_opacity == 0.5);
    }

    #[test]
    fn swapping_a_cell_with_itself_keeps_its_photo() {
        let mut book = b();
        let before = book.clone();
        // the same cell written two ways: page 1 as a number and as text
        let r = apply(&mut book, "book.swap", &json!({"from": {"page": 1, "cell": 0}, "to": {"page": "1", "cell": 0}})).unwrap();
        assert_eq!(book, before);
        assert_eq!((&r["from"], &r["to"]), (&json!(photo(&before, 0, 0)), &json!(photo(&before, 0, 0))));
        // a different cell still swaps, and an empty side moves the photo
        apply(&mut book, "book.swap", &json!({"from": {"page": 1, "cell": 0}, "to": {"page": 1, "cell": 1}})).unwrap();
        assert_eq!((photo(&book, 0, 0), photo(&book, 0, 1)), (photo(&before, 0, 1), photo(&before, 0, 0)));
        apply(&mut book, "book.place", &json!({"page": 1, "cell": 1, "photo": null})).unwrap();
        apply(&mut book, "book.swap", &json!({"from": {"page": 1, "cell": 0}, "to": {"page": 1, "cell": 1}})).unwrap();
        assert_eq!((photo(&book, 0, 0), photo(&book, 0, 1)), (None, photo(&before, 0, 1)));
        // a swap that names a missing cell or page changes nothing
        let snap = book.clone();
        for (f, t) in [(json!({"page": 1, "cell": 0}), json!({"page": 1, "cell": 9})), (json!({"page": 9, "cell": 0}), json!({"page": 1, "cell": 0}))]
        {
            assert!(apply(&mut book, "book.swap", &json!({"from": f, "to": t})).is_err());
            assert_eq!(book, snap);
        }
    }

    #[test]
    fn manual_kerning_by_command_survives_presets() {
        let mut book = b();
        let r = apply(&mut book, "book.type", &json!({"target": "pageText", "page": 1, "kern": {"at": 2, "amount": -40}})).unwrap();
        assert_eq!(r["kerns"], json!([{"at": 2, "amount": -40.0}]));
        apply(&mut book, "book.type", &json!({"target": "pageText", "page": 1, "preset": "Title"})).unwrap();
        let style = &book.pages[0].text.as_ref().unwrap().style;
        assert_eq!((style.size, style.kern_at(2)), (30.0, -40.0));
        // a preset saved from a kerned style carries no kerns
        apply(&mut book, "book.textPreset", &json!({"name": "K", "style": {"kerns": [{"at": 1, "amount": 5}]}})).unwrap();
        assert!(crate::text::find_preset(&book, "K").unwrap().kerns.is_empty());
        let r = apply(&mut book, "book.type", &json!({"target": "pageText", "page": 1, "clearKerns": true})).unwrap();
        assert!(r.get("kerns").is_none());
    }

    #[test]
    fn kerns_stay_on_their_letters_when_the_text_is_edited() {
        let mut book = b();
        // a cell's text
        apply(&mut book, "book.addPage", &json!({"template": "text-page"})).unwrap();
        let tp = json!(book.pages.len());
        apply(&mut book, "book.text", &json!({"page": tp, "cell": 0, "text": "Hello World"})).unwrap();
        for at in [4, 6, 8] {
            apply(&mut book, "book.type", &json!({"page": tp, "cell": 0, "kern": {"at": at, "amount": -30}})).unwrap();
        }
        // "Hello World" → "Hello, World": 'o' (4) stays, 'W' (6) is now 7, 'r' (8) is now 9
        apply(&mut book, "book.text", &json!({"page": tp, "cell": 0, "text": "Hello, World"})).unwrap();
        let kerns = |book: &Book| match &book.pages.last().unwrap().cells[0].content {
            CellContent::Text { style, .. } => style.kerns.iter().map(|k| k.at).collect::<Vec<_>>(),
            CellContent::Photo { .. } => panic!("not a text cell"),
        };
        assert_eq!(kerns(&book), [4, 7, 9]);
        // an edit that rewrites the letter a kern sat on drops that kern only
        apply(&mut book, "book.text", &json!({"page": tp, "cell": 0, "text": "Hellx, World"})).unwrap();
        assert_eq!(kerns(&book), [7, 9]);
        // photo captions and page text go through the same remap
        apply(&mut book, "book.photoText", &json!({"page": 1, "cell": 0, "text": "Sunset"})).unwrap();
        apply(&mut book, "book.type", &json!({"target": "photoText", "page": 1, "cell": 0, "kern": {"at": 3, "amount": 20}})).unwrap();
        apply(&mut book, "book.photoText", &json!({"page": 1, "cell": 0, "text": "The Sunset"})).unwrap();
        let style = match &book.pages[0].cells[0].content {
            CellContent::Photo { text: Some(t), .. } => t.style.clone(),
            _ => panic!("no caption"),
        };
        assert_eq!(style.kerns.iter().map(|k| k.at).collect::<Vec<_>>(), [7]);
        apply(&mut book, "book.pageText", &json!({"page": 1, "text": "Chapter"})).unwrap();
        apply(&mut book, "book.type", &json!({"target": "pageText", "page": 1, "kern": {"at": 5, "amount": 9}})).unwrap();
        // the same call may also set the kerns it wants (they are not remapped again)
        apply(&mut book, "book.pageText", &json!({"page": 1, "text": "Chapters", "style": {"kerns": [{"at": 0, "amount": 4}]}})).unwrap();
        let k = &book.pages[0].text.as_ref().unwrap().style.kerns;
        assert_eq!(k.iter().map(|k| k.at).collect::<Vec<_>>(), [0]);
    }

    #[test]
    fn a_template_change_carries_photos_captions_and_text_and_reports_the_rest() {
        let mut book = b();
        apply(&mut book, "book.addPage", &json!({"template": "1-caption"})).unwrap();
        let p = book.pages.len();
        apply(&mut book, "book.place", &json!({"page": p, "cell": 0, "photo": "7"})).unwrap();
        apply(&mut book, "book.photoText", &json!({"page": p, "cell": 0, "text": "Kept caption"})).unwrap();
        apply(&mut book, "book.text", &json!({"page": p, "cell": 1, "text": "My own words"})).unwrap();
        apply(&mut book, "book.pageText", &json!({"page": p, "text": "Page text"})).unwrap();
        // to a layout with a text cell: the photo, its caption and the typed text all arrive
        let r = apply(&mut book, "book.template", &json!({"page": p, "template": "1-text-side"})).unwrap();
        assert_eq!((r["unplaced"].clone(), r["droppedText"].clone()), (json!([]), json!(0)));
        let pg = &book.pages[p - 1];
        assert_eq!(pg.template, "1-text-side");
        assert!(matches!(&pg.cells[0].content, CellContent::Photo { photo: Some(id), text: Some(t), .. } if id == "7" && t.text == "Kept caption"));
        assert!(matches!(&pg.cells[1].content, CellContent::Text { text, .. } if text == "My own words"));
        assert_eq!(pg.text.as_ref().map(|t| t.text.as_str()), Some("Page text"));
        // to a layout with no text cell and fewer photo slots: both losses are reported
        apply(&mut book, "book.place", &json!({"page": p, "cell": 0, "photo": "7"})).unwrap();
        let r = apply(&mut book, "book.template", &json!({"page": p, "template": "blank"})).unwrap();
        assert_eq!((r["unplaced"].clone(), r["droppedText"].clone()), (json!(["7"]), json!(1)));
        // surplus photos beyond the new slots are listed, in order
        apply(&mut book, "book.template", &json!({"page": p, "template": "4-grid"})).unwrap();
        for (i, id) in ["a", "b", "c", "d"].iter().enumerate() {
            apply(&mut book, "book.place", &json!({"page": p, "cell": i, "photo": id})).unwrap();
        }
        let r = apply(&mut book, "book.template", &json!({"page": p, "template": "2-side"})).unwrap();
        assert_eq!(r["unplaced"], json!(["c", "d"]));
        assert_eq!((photo(&book, p - 1, 0).as_deref(), photo(&book, p - 1, 1).as_deref()), (Some("a"), Some("b")));
    }

    #[test]
    fn bad_input_is_an_error_and_changes_nothing() {
        let mut book = b();
        let snapshot = book.clone();
        for (id, p) in [
            ("book.nope", json!({})),
            ("book.settings", json!({"jpegQuality": 0})),
            ("book.settings", json!({"resolution": 100000})),
            ("book.settings", json!({"size": "custom", "width": f64::MAX})),
            ("book.settings", json!({"bleed": -1})),
            ("book.cell", json!({"page": 1, "cell": 0, "zoom": 1e9})),
            ("book.cell", json!({"page": 1, "cell": 0, "zoom": "x"})),
            ("book.cell", json!({"page": 1, "cell": 0, "pan": [9, 9]})),
            ("book.cell", json!({"page": 99, "cell": 0})),
            ("book.cell", json!({"page": 1, "cell": 99})),
            ("book.cell", json!({"page": 0, "cell": 0})),
            ("book.type", json!({"page": 1, "cell": 0, "style": {"size": -3}})),
            ("book.type", json!({"page": 1, "cell": 0, "style": {"columns": 99}})),
            ("book.type", json!({"page": 1, "cell": 0, "target": "x"})),
            ("book.background", json!({"color": "#zzzzzz"})),
            ("book.background", json!({"photoOpacity": 5})),
            ("book.removePage", json!({"page": "front"})),
            ("book.template", json!({"page": 1, "template": "nope"})),
            ("book.autoLayout", json!({"preset": "nope", "photos": ["1"]})),
            ("book.autoLayout", json!({"photos": [{"x": 1}]})),
            ("book.swap", json!({"from": {"page": 1, "cell": 0}})),
            ("book.text", json!({"page": 1, "cell": 0, "text": "x"})),
            ("book.textPreset", json!({"name": " "})),
            ("book.favorite", json!({"template": "nope"})),
            ("book.pageNumbers", json!({"position": "middle"})),
            ("book.type", json!({"target": "numbers", "kern": {"at": 0, "amount": 1e9}})),
            ("book.type", json!({"target": "numbers", "kern": {"at": -1, "amount": 10}})),
            ("book.type", json!({"target": "numbers", "style": {"kerns": [{"at": 0, "amount": "x"}]}})),
        ] {
            assert!(apply(&mut book, id, &p).is_err(), "{id} {p}");
            assert_eq!(book, snapshot, "{id} changed the book");
        }
    }

    #[test]
    fn a_hex_colour_is_six_hex_digits_and_nothing_else() {
        for ok in ["#f0e8d8", "f0e8d8", " #F0E8D8 ", "#000000"] {
            assert!(color_of(&json!(ok)).is_ok(), "{ok}");
        }
        assert_eq!(color_of(&json!("#0a0b0c")).unwrap(), [10, 11, 12]);
        // a sign is accepted by a plain radix parse of each pair ('+f' is 15), but is no digit
        for bad_colour in ["#+f+f+f", "#-1-1-1", "#+1+2+3", "#fff", "#ff00ff0", "#gggggg", "", "#"] {
            assert!(color_of(&json!(bad_colour)).is_err(), "{bad_colour:?}");
        }
        assert!(color_of(&json!([1, 2, 3])).is_ok());
        let mut book = b();
        let snap = book.clone();
        assert!(apply(&mut book, "book.background", &json!({"color": "#+f+f+f"})).is_err());
        assert_eq!(book, snap);
    }

    #[test]
    fn a_misspelt_or_unknown_parameter_is_an_error_not_a_no_op() {
        let mut book = b();
        let snap = book.clone();
        for (id, p) in [
            // misspelt top-level keys (a missing `photo` used to empty the cell and report success)
            ("book.place", json!({"page": 1, "cell": 0, "phto": "5"})),
            ("book.place", json!({"page": 1, "cell": 0})),
            ("book.cell", json!({"page": 1, "cell": 0, "zom": 2})),
            ("book.settings", json!({"jpegQualty": 50})),
            ("book.settings", json!({"width": 5})),
            ("book.settings", json!({"size": "a4", "width": 5})),
            ("book.guides", json!({"shw": false})),
            ("book.pageNumbers", json!({"shw": true})),
            ("book.favorite", json!({"template": "4-grid", "onn": true})),
            ("book.get", json!({"x": 1})),
            ("book.clearLayout", json!({"x": 1})),
            ("book.swap", json!({"from": {"page": 1, "cell": 0, "extra": 1}, "to": {"page": 1, "cell": 1}})),
            ("book.swap", json!({"from": {"page": 1, "cell": 0}, "to": {"page": 1, "cell": 1}, "x": 1})),
            // misspelt keys inside a style or padding or kern
            ("book.photoText", json!({"page": 1, "cell": 0, "sizee": 5})),
            ("book.photoText", json!({"page": 1, "cell": 0, "style": {"sise": 8}})),
            ("book.pageText", json!({"page": 1, "posiiton": "top"})),
            ("book.pageText", json!({"page": 1, "style": {"tracing": 5}})),
            ("book.type", json!({"page": 1, "cell": 0, "style": {"colour": [1, 2, 3]}})),
            ("book.type", json!({"page": 1, "cell": 0, "kern": {"at": 1, "amnt": 5}})),
            ("book.type", json!({"target": "numbers", "style": {"colour": [1, 2, 3]}})),
            ("book.textPreset", json!({"name": "X", "style": {"sise": 5}})),
            ("book.pageNumbers", json!({"style": {"sise": 5}})),
            ("book.cell", json!({"page": 1, "cell": 0, "padding": {"topp": 1}})),
            // parameters that are not an object
            ("book.cell", json!([1, 2])),
            ("book.get", json!("x")),
        ] {
            assert!(apply(&mut book, id, &p).is_err(), "{id} {p} reported success");
            assert_eq!(book, snap, "{id} {p} changed the book");
        }
        // null parameters are an empty object; known keys are all accepted
        assert!(apply(&mut book, "book.get", &Value::Null).is_ok());
        assert!(apply(&mut book, "book.type", &json!({"target": "numbers", "style": {"size": 8, "kerns": []}})).is_ok());
    }

    #[test]
    fn a_wrong_typed_parameter_is_an_error_not_an_absent_one() {
        let mut book = b();
        let snap = book.clone();
        for (id, p) in [
            ("book.favorite", json!({"template": "4-grid", "on": "false"})),
            ("book.photoText", json!({"page": 1, "cell": 0, "enabled": "false"})),
            ("book.pageText", json!({"page": 1, "enabled": 0})),
            ("book.settings", json!({"size": 5})),
            ("book.settings", json!({"name": 5})),
            ("book.settings", json!({"paper": 5})),
            ("book.settings", json!({"colorProfile": []})),
            ("book.settings", json!({"bleed": "9"})),
            ("book.cell", json!({"page": 1, "cell": 0, "fill": "false"})),
            ("book.cell", json!({"page": 1, "cell": 0, "linked": 1})),
            ("book.guides", json!({"show": "no"})),
            ("book.pageNumbers", json!({"show": "true"})),
            ("book.pageNumbers", json!({"offset": "3"})),
            ("book.pageNumbers", json!({"page": 1, "hide": "yes"})),
            ("book.background", json!({"photoOpacity": "0.5"})),
            ("book.background", json!({"clear": "true"})),
            ("book.background", json!({"applyToAll": 1})),
            ("book.textPreset", json!({"name": "X", "style": {}, "delete": "true"})),
            ("book.type", json!({"target": 5, "page": 1})),
            ("book.type", json!({"target": "numbers", "clearKerns": "true"})),
            ("book.addPage", json!({"blank": "true"})),
            ("book.addPage", json!({"template": 4})),
            ("book.new", json!({"name": 7})),
        ] {
            assert!(apply(&mut book, id, &p).is_err(), "{id} {p} reported success");
            assert_eq!(book, snap, "{id} {p} changed the book");
        }
    }
}
