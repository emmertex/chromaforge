pub const APP_PAGE: &str = lcc_brand::WEBSITE;

pub const GITHUB: &str = lcc_brand::REPOSITORY;

pub const HELP: &str = lcc_brand::DOCS;

pub const DISCORD: &str = lcc_brand::DISCORD;

pub const FEEDBACK: &str = lcc_brand::REPOSITORY_ISSUES;

pub const LINKS: &[(&str, &str, &str)] = &[
    ("app.help", "{app} Help", HELP),
    ("app.website", "{app} Website", APP_PAGE),
    ("app.github", "{app} Source Code", GITHUB),
    ("app.feedback", "Send Feedback…", FEEDBACK),
    ("app.discord", "Join the Discord", DISCORD),
];

pub fn url_of(cmd: &str) -> Option<&'static str> {
    LINKS.iter().find(|(id, _, _)| *id == cmd).map(|(_, _, u)| *u)
}

pub fn open(app: &mut crate::LccApp, url: &str) -> Result<serde_json::Value, String> {
    let open = app.services.open_url.as_mut().ok_or("can't open links here")?;
    open(url)?;
    Ok(serde_json::json!({ "url": url }))
}

pub fn web_preview_dir() -> std::path::PathBuf {
    std::env::temp_dir().join(format!("{}-web-preview-{}", lcc_brand::BINARY, std::process::id()))
}

pub fn file_url(path: &std::path::Path) -> String {
    let path = path.display().to_string().replace('\\', "/");
    if path.starts_with('/') { format!("file://{path}") } else { format!("file:///{path}") }
}

/// Immich servers the user connected or typed in: their pages open even over plain `http://` (a
/// server at home or over a VPN often has no certificate). Replaced by [`open_server_page`] before
/// every open, so a removed account stops counting.
#[cfg(not(target_arch = "wasm32"))]
static SERVERS: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

#[cfg(not(target_arch = "wasm32"))]
fn servers() -> std::sync::MutexGuard<'static, Vec<String>> {
    SERVERS.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Open a page on an Immich server (a published or linked photo, the API-key page): its
/// `http://` address is allowed when it is one of the connected accounts or the address typed
/// into the connect form; any other link is held to [`check_browser_url`] as usual.
#[cfg(not(target_arch = "wasm32"))]
pub fn open_server_page(app: &mut crate::LccApp, url: &str) -> Result<serde_json::Value, String> {
    let mut known: Vec<String> = app.session.immich_accounts().map(|a| a.immich.iter().map(|x| x.url.clone()).collect()).unwrap_or_default();
    known.push(app.immich.url.clone());
    *servers() = known;
    open(app, url)
}

pub fn check_browser_url(url: &str) -> Result<(), String> {
    if url.starts_with("https://") {
        return Ok(());
    }
    #[cfg(not(target_arch = "wasm32"))]
    if url.starts_with("http://") && servers().iter().any(|base| lcc_immich::client::on_server(base, url)) {
        return Ok(());
    }
    let index = web_preview_dir().join("index.html");
    if url.starts_with("file://") && url == file_url(&index) && index.is_file() {
        return Ok(());
    }
    Err("only https links are opened".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_policy_allows_https_and_only_the_generated_preview() {
        assert!(check_browser_url("https://example.com/a?b#c").is_ok());
        for bad in ["http://example.com", "javascript:alert(1)", "ftp://x", "file:///etc/passwd", "file:///C:/Windows/win.ini", "", "file://"] {
            assert!(check_browser_url(bad).is_err(), "{bad}");
        }
        let dir = web_preview_dir();
        let index = dir.join("index.html");
        let _ = std::fs::remove_dir_all(&dir);
        assert!(check_browser_url(&file_url(&index)).is_err(), "not generated yet");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&index, "<html></html>").unwrap();
        std::fs::write(dir.join("other.html"), "x").unwrap();
        assert!(check_browser_url(&file_url(&index)).is_ok());
        assert!(check_browser_url(&file_url(&dir.join("other.html"))).is_err());
        assert!(check_browser_url(&format!("{}/../index.html", file_url(&dir))).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_published_copy_on_an_http_immich_server_opens_and_other_http_links_dont() {
        let opened = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let seen = opened.clone();
        let services = crate::Services {
            png: None,
            // the desktop's policy, as apps/app/src/main.rs runs it
            open_url: Some(Box::new(move |u: &str| {
                check_browser_url(u)?;
                seen.lock().unwrap().push(u.to_string());
                Ok(())
            })),
            ..Default::default()
        };
        let mut app = crate::LccApp::new(lcc_engine::Session::new(), services);
        let base = "http://nas-links-test:2283";
        app.session.immich_accounts().unwrap().upsert(lcc_immich::accounts::Account {
            id: lcc_immich::accounts::Account::make_id(base, "u1"),
            url: base.into(),
            ..Default::default()
        });
        let page = lcc_immich::client::asset_web_url(base, "abc");
        let copy = lcc_engine::cmd::publish::Destination {
            service: "svc-1".into(),
            service_name: "Immich".into(),
            kind: "immich".into(),
            collection: lcc_catalog::AlbumId(1),
            collection_name: "Family".into(),
            url: Some(page.clone()),
            file: None,
        };
        crate::panels::cells::open_destination(&mut app, &copy);
        assert_eq!(opened.lock().unwrap().clone(), vec![page.clone()]);

        for bad in
            ["http://nas-links-test:2284/photos/abc", "http://evil.example/?http://nas-links-test:2283", "http://nas-links-test:2283@evil.example/"]
        {
            assert!(open_server_page(&mut app, bad).is_err(), "{bad}");
            assert!(open(&mut app, bad).is_err(), "{bad}");
        }
        // the API-key page of the address typed into the connect form, before it is connected
        app.immich.url = "http://new-nas-links-test:2283".into();
        let key_page = lcc_immich::client::api_key_page(&app.immich.url);
        assert!(open_server_page(&mut app, &key_page).is_ok());

        app.session.immich_accounts().unwrap().immich.clear();
        app.immich.url.clear();
        crate::panels::cells::open_destination(&mut app, &copy);
        assert_eq!(opened.lock().unwrap().len(), 2, "a removed account's server is no longer trusted");
    }
}
