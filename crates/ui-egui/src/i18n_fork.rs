pub(crate) fn overlay(code: &str) -> Option<&'static str> {
    match code {
        "de" => Some(include_str!("../locales/fork/de.json")),
        "es" => Some(include_str!("../locales/fork/es.json")),
        "fr" => Some(include_str!("../locales/fork/fr.json")),
        "ja" => Some(include_str!("../locales/fork/ja.json")),
        "pt-br" => Some(include_str!("../locales/fork/pt-br.json")),
        "ru" => Some(include_str!("../locales/fork/ru.json")),
        "uk" => Some(include_str!("../locales/fork/uk.json")),
        "zh-hans" => Some(include_str!("../locales/fork/zh-hans.json")),
        "zh-hant" => Some(include_str!("../locales/fork/zh-hant.json")),

        "pl" => Some(include_str!("../locales/fork/pl.json")),
        "cs" => Some(include_str!("../locales/fork/cs.json")),
        "it" => Some(include_str!("../locales/fork/it.json")),
        "ka" => Some(include_str!("../locales/fork/ka.json")),
        "sv" => Some(include_str!("../locales/fork/sv.json")),
        "fi" => Some(include_str!("../locales/fork/fi.json")),
        "id" => Some(include_str!("../locales/fork/id.json")),
        "vi" => Some(include_str!("../locales/fork/vi.json")),
        _ => None,
    }
}
