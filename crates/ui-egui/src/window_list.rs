use std::sync::LazyLock;

pub(crate) struct Window {
    pub name: String,
    pub modal: bool,

    pub survey: String,

    /// The id it is drawn with, when it has one of its own.
    pub id: Option<egui::Id>,

    pub checked: Option<egui::Id>,

    /// The window itself, or each dialog it shows.
    pub shows: Vec<Shown>,
}

#[derive(Debug)]
pub(crate) struct Shown {
    pub name: String,
    pub content: String,
    pub width: Option<f32>,
    pub compact_width: Option<f32>,
}

pub(crate) static WINDOWS: LazyLock<Vec<Window>> = LazyLock::new(|| {
    let v: serde_json::Value = serde_json::from_str(include_str!("../windows.json")).expect("windows.json is JSON");
    let s = |w: &serde_json::Value, k: &str| w.get(k).and_then(serde_json::Value::as_str).map(str::to_string);
    v["windows"]
        .as_array()
        .expect("a \"windows\" array")
        .iter()
        .map(|w| {
            let name = s(w, "name").expect("a name");
            let width = |w: &serde_json::Value, k: &str| w.get(k).and_then(serde_json::Value::as_f64).map(|n| n as f32);
            let shown = |w: &serde_json::Value| Shown {
                name: s(w, "name").expect("a name"),
                content: s(w, "content").expect("what it holds"),
                width: width(w, "width"),
                compact_width: width(w, "compactWidth"),
            };
            let shows = match w.get("shows").and_then(serde_json::Value::as_array) {
                Some(dialogs) => dialogs.iter().map(shown).collect(),
                None => vec![shown(w)],
            };
            let modal = s(w, "kind").as_deref() == Some("modal");
            let parts: Vec<&str> =
                w.get("id").and_then(serde_json::Value::as_array).into_iter().flatten().filter_map(serde_json::Value::as_str).collect();
            let id = parts.split_first().map(|(first, rest)| rest.iter().fold(egui::Id::new(*first), |id, part| id.with(*part)));
            Window {
                survey: s(w, "survey").unwrap_or_else(|| name.clone()),
                id,
                checked: id.filter(|_| modal && w.get("notModalWhen").is_none()),
                name,
                modal,
                shows,
            }
        })
        .collect()
});

pub(crate) fn assert_no_uncounted_modal(ctx: &egui::Context) {
    let shown = ctx.memory(|m| m.areas().visible_layer_ids());
    for w in WINDOWS.iter() {
        if let Some(id) = w.checked
            && shown.iter().any(|layer| layer.id == id)
        {
            panic!(
                "{} is on screen while `keyboard::modal_open` is false: windows.json lists it as a modal, so count it there \
                 (or make it an exception with its reason)",
                w.name
            );
        }
    }
}
