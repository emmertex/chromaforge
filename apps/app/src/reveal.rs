//! Revealing photos in the Linux/BSD file manager. Adapted from upstream #4653 (issues #4652,
//! #4658 there): a file is selected through `org.freedesktop.FileManager1.ShowItems` over D-Bus
//! (several files in one window), and only where that service is missing does the parent folder
//! open with `xdg-open`, which is spawned without waiting so the app never freezes until the file
//! manager window closes.

/// `file://` URI for `ShowItems`: every byte outside the unreserved set (and `/`) is
/// percent-encoded, so spaces and non-ASCII names survive the D-Bus call.
pub(crate) fn file_uri(path: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(path.len().saturating_add(7));
    out.push_str("file://");
    for &byte in path.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => out.push(char::from(byte)),
            _ => {
                out.push('%');
                out.push(HEX.get(usize::from(byte >> 4)).map_or('0', |&c| char::from(c)));
                out.push(HEX.get(usize::from(byte & 0xF)).map_or('0', |&c| char::from(c)));
            }
        }
    }
    out
}

/// `ShowItems` on the running file manager (Linux: `zbus` is a Linux dependency). Managers
/// without `FileManager1` answer with an error and the caller falls back to `xdg-open`.
#[cfg(target_os = "linux")]
fn show_items(uris: &[String]) -> Result<(), String> {
    let connection = zbus::blocking::connection::Builder::session()
        .map_err(|e| e.to_string())?
        .method_timeout(std::time::Duration::from_secs(2))
        .build()
        .map_err(|e| e.to_string())?;
    let proxy =
        zbus::blocking::Proxy::new(&connection, "org.freedesktop.FileManager1", "/org/freedesktop/FileManager1", "org.freedesktop.FileManager1")
            .map_err(|e| e.to_string())?;
    let startup_id = "";
    proxy.call::<_, _, ()>("ShowItems", &(uris, startup_id)).map_err(|e| e.to_string())
}

#[cfg(not(target_os = "linux"))]
fn show_items(_: &[String]) -> Result<(), String> {
    Err("no FileManager1 on this system".into())
}

/// Opens `dir` with `xdg-open` without waiting for it; the child is reaped on a thread so no
/// zombie is left behind.
fn xdg_open_dir(dir: &str) -> Result<(), String> {
    let mut child = std::process::Command::new("xdg-open").arg(dir).spawn().map_err(|e| format!("xdg-open: {e}"))?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// Reveals one path: a folder opens, a file is selected in its folder, falling back to opening
/// the folder.
pub(crate) fn reveal_one(path: &str) -> Result<(), String> {
    let p = std::path::Path::new(path);
    if p.is_dir() {
        return xdg_open_dir(path);
    }
    if show_items(std::slice::from_ref(&file_uri(path))).is_ok() {
        return Ok(());
    }
    let dir = p.parent().map(|d| d.to_string_lossy().to_string()).filter(|d| !d.is_empty()).unwrap_or_else(|| ".".into());
    xdg_open_dir(&dir)
}

/// Reveals several files: one `ShowItems` call selects them all in one window; without the
/// service, the first file's folder opens, as a single reveal does.
pub(crate) fn reveal_files(paths: &[String]) -> Result<(), String> {
    let Some(first) = paths.first() else { return Err("no photo selected".into()) };
    if paths.len() > 1 {
        let uris: Vec<String> = paths.iter().map(|path| file_uri(path)).collect();
        if show_items(&uris).is_ok() {
            return Ok(());
        }
    }
    reveal_one(first)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_uris_encode_for_show_items() {
        assert_eq!(file_uri("/photos/IMG_0001.CR3"), "file:///photos/IMG_0001.CR3");
        assert_eq!(file_uri("/home/Me/My Photos/IMG 1.jpg"), "file:///home/Me/My%20Photos/IMG%201.jpg");
        assert_eq!(file_uri("/photos/café-étude.jpg"), "file:///photos/caf%C3%A9-%C3%A9tude.jpg");
        assert_eq!(file_uri("/photos/a#b%c.jpg"), "file:///photos/a%23b%25c.jpg");
    }

    #[test]
    fn revealing_nothing_is_an_error() {
        assert!(reveal_files(&[]).is_err());
    }
}
